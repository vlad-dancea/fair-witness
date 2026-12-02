//! Checks the user documentation against the repository: every relative link and anchor resolves,
//! and `docs/scripting.md` names every event the headless mode prints.
//!
//! External `http` links are not fetched, apart from the documentation link in `project.rs`,
//! which points at a file of this repository.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const REPOSITORY_URL: &str = "https://github.com/vlad-dancea/fair-witness/blob/main/";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn markdown_files() -> Vec<PathBuf> {
    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                files.push(path);
            }
        }
    }
    let root = root();
    let mut files = vec![root.join("README.md"), root.join("scenarios/README.md")];
    collect(&root.join("docs"), &mut files);
    files
}

/// The lines of a Markdown file outside fenced code blocks.
fn prose_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut fenced = false;
    text.lines().filter(move |line| {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            return false;
        }
        !fenced
    })
}

/// The anchors GitHub gives the headings of a Markdown file. A heading that repeats an earlier one
/// gets `-1`, `-2` and so on.
fn anchors(text: &str) -> HashSet<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut anchors = HashSet::new();
    for line in prose_lines(text) {
        let Some(heading) = line.strip_prefix('#') else {
            continue;
        };
        let heading = heading.trim_start_matches('#').trim();
        let slug: String = heading
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let count = seen.iter().filter(|earlier| **earlier == slug).count();
        anchors.insert(if count == 0 {
            slug.clone()
        } else {
            format!("{slug}-{count}")
        });
        seen.push(slug);
    }
    anchors
}

/// The targets of the inline links and images `[text](target)` in a Markdown file. Code spans are
/// not skipped, so a code span must not contain `](`.
fn link_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for line in prose_lines(text) {
        let mut rest = line;
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else {
                break;
            };
            let target = rest[..end].split_whitespace().next().unwrap_or("");
            targets.push(target.to_string());
            rest = &rest[end..];
        }
    }
    targets
}

/// What is wrong with the link from the file `from`, if anything. `target` is `path#anchor`, and
/// either part may be empty.
fn broken(from: &Path, target: &str) -> Option<String> {
    let (path, anchor) = match target.split_once('#') {
        Some((path, anchor)) => (path, Some(anchor)),
        None => (target, None),
    };
    let file = if path.is_empty() {
        from.to_path_buf()
    } else {
        from.parent().unwrap().join(path)
    };
    if !file.exists() {
        return Some("the file does not exist".to_string());
    }
    let anchor = anchor?;
    if file.extension().is_none_or(|extension| extension != "md") {
        return None;
    }
    let text = fs::read_to_string(&file).unwrap();
    (!anchors(&text).contains(anchor)).then(|| {
        format!(
            "{} has no heading with the anchor #{anchor}",
            file.file_name().unwrap().to_string_lossy()
        )
    })
}

fn is_external(target: &str) -> bool {
    target.contains("://") || target.starts_with("mailto:")
}

#[test]
fn relative_links_and_anchors_resolve() {
    let mut problems = Vec::new();
    for file in markdown_files() {
        let text = fs::read_to_string(&file).unwrap();
        for target in link_targets(&text) {
            if is_external(&target) {
                continue;
            }
            if let Some(problem) = broken(&file, &target) {
                problems.push(format!("{}: ({target}) {problem}", file.display()));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "broken links:\n{}",
        problems.join("\n")
    );
}

#[test]
fn documentation_link_in_the_ignore_template_resolves() {
    let source =
        fs::read_to_string(root().join("crates/fair-witness-core/src/project.rs")).unwrap();
    let target = source
        .split_whitespace()
        .find_map(|word| word.strip_prefix(REPOSITORY_URL))
        .expect("project.rs has no link to a file of the repository");
    let docs_file = root().join(target.split('#').next().unwrap());
    let problem = broken(
        &docs_file,
        &target[target.find('#').unwrap_or(target.len())..],
    );
    assert_eq!(
        problem, None,
        "the link in project.rs to {target} is broken"
    );
}

/// The snake case names that serde gives the variants of the enum `name` in `source`, whose
/// variants are indented by four spaces.
fn variant_names(source: &str, name: &str) -> Vec<String> {
    let header = format!("pub enum {name} {{");
    let body = source
        .lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| *line != "}");
    let names: Vec<String> = body
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|line| {
            let end = line
                .find(|c: char| !c.is_alphanumeric())
                .unwrap_or(line.len());
            let mut snake = String::new();
            for (index, c) in line[..end].chars().enumerate() {
                if c.is_uppercase() && index > 0 {
                    snake.push('_');
                }
                snake.extend(c.to_lowercase());
            }
            snake
        })
        .collect();
    assert!(!names.is_empty(), "found no variants of {name}");
    names
}

/// Trace names that `docs/scripting.md` does not mention yet. The pull request that documents the
/// steps of a review removes them from here, and the test fails until it does.
const TRACE_NAMES_TO_DOCUMENT: &[&str] = &[
    "model",
    "prompt",
    "sent",
    "request",
    "rate_limited",
    "retrying",
    "effort_not_allowed",
    "reply",
    "tool_result",
    "failed",
];

#[test]
fn scripting_guide_names_every_event_and_trace() {
    let core = root().join("crates/fair-witness-core/src");
    let events = variant_names(
        &fs::read_to_string(core.join("session.rs")).unwrap(),
        "Event",
    );
    let traces = variant_names(
        &fs::read_to_string(core.join("review/mod.rs")).unwrap(),
        "Trace",
    );
    let guide = fs::read_to_string(root().join("docs/scripting.md")).unwrap();
    let named =
        |name: &str| guide.contains(&format!("`{name}`")) || guide.contains(&format!("\"{name}\""));

    let mut problems = Vec::new();
    for (kind, names) in [("event", &events), ("trace", &traces)] {
        for name in names {
            let waived = kind == "trace" && TRACE_NAMES_TO_DOCUMENT.contains(&name.as_str());
            match (named(name), waived) {
                (false, false) => problems.push(format!(
                    "the {kind} `{name}` is not named in docs/scripting.md. Document it there."
                )),
                (true, true) => problems.push(format!(
                    "the trace `{name}` is documented now. Remove it from TRACE_NAMES_TO_DOCUMENT."
                )),
                _ => {}
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
