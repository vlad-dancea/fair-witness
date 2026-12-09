use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{MAX_REQUEST_BYTES, Questions, body};

/// How much of a file's text went to Jev, when it had to be cut to fit the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub path: String,
    /// The bytes of the text that went out, before JSON escaping.
    pub sent: usize,
    /// The bytes of the text that `Tools::read` gave.
    pub read: usize,
}

/// A request whose texts fit `MAX_REQUEST_BYTES`, or the bytes of the request with each text cut
/// to its `least` when even that does not fit.
pub(super) enum Fitted {
    /// The body, and for each text that had to be cut, how many of its bytes went out.
    Fits {
        body: Vec<u8>,
        sent: Vec<Option<usize>>,
    },
    TooLarge(usize),
}

/// The request whose state `state` builds from `texts`, each cut to an even share of the bytes
/// that the rest of the request leaves, but never below its `least`. `state` has to put each text
/// into one JSON string, so that the text costs the request what its escaped form adds.
pub(super) fn fit<Id: Serialize>(
    texts: &[String],
    questions: &Questions<Id>,
    state: impl Fn(&[&str]) -> Value,
) -> Result<Fitted> {
    let fixed = body(&state(&vec![""; texts.len()]), questions)?.len();
    let least: Vec<usize> = texts.iter().map(|text| least(text)).collect();
    let smallest = fixed + least.iter().sum::<usize>();
    let Some(spare) = MAX_REQUEST_BYTES.checked_sub(smallest) else {
        return Ok(Fitted::TooLarge(smallest));
    };
    let extra: Vec<usize> = texts
        .iter()
        .zip(&least)
        .map(|(text, least)| escaped_len(text) - least)
        .collect();
    let cut: Vec<Option<(String, usize)>> = texts
        .iter()
        .zip(&least)
        .zip(shares(&extra, spare))
        .map(|((text, least), share)| cut(text, least + share))
        .collect();
    let sent_texts: Vec<&str> = texts
        .iter()
        .zip(&cut)
        .map(|(text, cut)| cut.as_ref().map_or(text.as_str(), |(cut, _)| cut.as_str()))
        .collect();
    let body = body(&state(&sent_texts), questions)?;
    debug_assert!(
        body.len() <= MAX_REQUEST_BYTES,
        "a fitted request holds {} bytes",
        body.len()
    );
    Ok(Fitted::Fits {
        body,
        sent: cut
            .into_iter()
            .map(|cut| cut.map(|(_, sent)| sent))
            .collect(),
    })
}

/// An even split of `room` bytes among texts that cost `costs`. A text that needs less than its
/// share leaves the rest to the others, so no text gets more than it costs, and none gets less
/// than `room / costs.len()` unless it costs less.
fn shares(costs: &[usize], room: usize) -> Vec<usize> {
    let mut cheapest_first: Vec<usize> = (0..costs.len()).collect();
    cheapest_first.sort_by_key(|&i| costs[i]);
    let mut shares = vec![0; costs.len()];
    let mut left = room;
    for (given, &i) in cheapest_first.iter().enumerate() {
        let share = costs[i].min(left / (costs.len() - given));
        shares[i] = share;
        left -= share;
    }
    shares
}

/// The fewest bytes that `text` may take in a request: all of it, or its first character and the
/// line of a cut.
fn least(text: &str) -> usize {
    let first = text
        .chars()
        .next()
        .map_or(0, |c| escaped_len(c.encode_utf8(&mut [0; 4])));
    escaped_len(text).min(longest_marker(text) + first)
}

/// `text` cut to take at most `share` bytes in a request, with a line that says so, and the
/// bytes of `text` it keeps, or `None` when `text` fits whole. `share` has to be at least
/// `least(text)`, so that the cut keeps the first character.
fn cut(text: &str, share: usize) -> Option<(String, usize)> {
    if escaped_len(text) <= share {
        return None;
    }
    let room = share - longest_marker(text);
    let mut used = 0;
    let mut sent = 0;
    for (at, c) in text.char_indices() {
        used += escaped_len(c.encode_utf8(&mut [0; 4]));
        if used > room {
            break;
        }
        sent = at + c.len_utf8();
    }
    Some((
        format!("{}{}", &text[..sent], marker(sent, text.len())),
        sent,
    ))
}

fn marker(sent: usize, read: usize) -> String {
    format!("\n[cut to fit Jev's request: showing {sent} of {read} bytes]")
}

/// The bytes of the line of a cut of `text` at its longest, which is when it shows every byte.
fn longest_marker(text: &str) -> usize {
    escaped_len(&marker(text.len(), text.len()))
}

/// The bytes `text` takes in a JSON string, without the quotes, as serde_json escapes it.
fn escaped_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if c < ' ' => 6,
            c => c.len_utf8(),
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_room_evenly_and_hands_on_what_a_short_text_leaves() {
        let split = [
            shares(&[100, 100], 50),
            shares(&[100, 10], 60),
            shares(&[1000, 10, 20], 90),
            shares(&[5, 5], 100),
            shares(&[7, 7, 7], 10),
            shares(&[], 10),
        ];

        assert_eq!(
            split,
            [
                vec![25, 25],
                vec![50, 10],
                vec![60, 10, 20],
                vec![5, 5],
                vec![3, 3, 4],
                vec![],
            ]
        );
    }

    #[test]
    fn cuts_a_text_on_a_char_boundary_to_its_share_with_a_line_that_says_so() {
        let accents = "é".repeat(100);
        // `"` and `\` take two bytes in the request, and a control character six.
        let escapes = format!("\"\\\u{1}{}", "a".repeat(100));
        let line = |sent, read| escaped_len(&marker(sent, read));

        let cut = [
            cut("short", 5),
            cut(&accents, line(200, 200) + 5),
            cut(&escapes, line(103, 103) + 10),
            cut(&accents, least(&accents)),
        ];

        assert_eq!(
            cut,
            [
                None,
                Some((
                    "éé\n[cut to fit Jev's request: showing 4 of 200 bytes]".to_string(),
                    4
                )),
                Some((
                    "\"\\\u{1}\n[cut to fit Jev's request: showing 3 of 103 bytes]".to_string(),
                    3
                )),
                Some((
                    "é\n[cut to fit Jev's request: showing 2 of 200 bytes]".to_string(),
                    2
                )),
            ]
        );
    }

    #[test]
    fn counts_a_text_as_serde_json_escapes_it() {
        let text = "a\"b\\c\nd\u{1}e\u{7f}é\u{1F600}\t";

        assert_eq!(
            escaped_len(text),
            serde_json::to_string(text).unwrap().len() - 2
        );
    }
}
