//! Which servers fair-witness sends secrets to over plain HTTP, how it reaches them, and which
//! failures are worth sending a request again for.

use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

/// A web address as a person typed it, read the way fair-witness saves, compares and sends
/// requests to it: `https://` is assumed when no scheme is given, the path loses a trailing `/`
/// and the fragment, which never reaches the server, is dropped. The query stays as typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WebUrl(String);

impl WebUrl {
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        // Only at the start, since a path or query may hold another address.
        let has_scheme = input.split_once("://").is_some_and(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        });
        let with_scheme = if has_scheme {
            input.to_string()
        } else {
            format!("https://{input}")
        };
        match Url::parse(&with_scheme) {
            Ok(mut url) if matches!(url.scheme(), "http" | "https") && url.has_host() => {
                url.set_fragment(None);
                let path = url.path().trim_end_matches('/').to_string();
                url.set_path(&path);
                Ok(Self(match url.query() {
                    Some(_) => url.into(),
                    // The url crate writes an empty path as `/`.
                    None => url.as_str().trim_end_matches('/').to_string(),
                }))
            }
            _ => bail!("{input} is not a web address like https://example.org"),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn for_secrets(&self) -> Result<SecretUrl, InTheClear> {
        SecretUrl::check(self.clone())
    }
}

impl AsRef<str> for WebUrl {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WebUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for WebUrl {
    type Error = anyhow::Error;

    fn try_from(input: String) -> Result<Self> {
        Self::parse(&input)
    }
}

impl From<WebUrl> for String {
    fn from(url: WebUrl) -> Self {
        url.0
    }
}

/// An address that a secret may be sent to: one that does not use plain HTTP to another machine
/// than this one. `U` is a [`WebUrl`] for an address a person typed, or a `String` for one a
/// server named, kept as it was named.
#[derive(Debug)]
pub struct SecretUrl<U = WebUrl>(U);

/// Why a secret may not go to an address: it uses plain HTTP to another machine, where anyone
/// along the way could read it.
#[derive(Debug)]
pub struct InTheClear;

impl<U: AsRef<str>> SecretUrl<U> {
    /// An address without a scheme is HTTPS, as [`WebUrl::parse`] reads it.
    fn check(url: U) -> Result<Self, InTheClear> {
        let in_the_clear = Url::parse(url.as_ref().trim())
            .is_ok_and(|parsed| parsed.scheme() == "http" && !on_this_machine(&parsed));
        if in_the_clear {
            Err(InTheClear)
        } else {
            Ok(Self(url))
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_ref()
    }

    /// A GET request for `path` on this server, with `token` as its bearer token when there is
    /// one.
    pub(crate) fn get(
        &self,
        http: &Client,
        path: &str,
        token: Option<&str>,
    ) -> Result<RequestBuilder> {
        Ok(with_token(http.get(under(self.as_str(), path)?), token))
    }

    /// A POST request for `path` on this server that carries the JSON `body`, with `token` as its
    /// bearer token when there is one.
    pub(crate) fn post_json(
        &self,
        http: &Client,
        path: &str,
        body: Vec<u8>,
        token: Option<&str>,
    ) -> Result<RequestBuilder> {
        let request = http
            .post(under(self.as_str(), path)?)
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        Ok(with_token(request, token))
    }

    /// A POST request to this address that carries `form`, which may hold a password or token.
    pub(crate) fn post_form(&self, http: &Client, form: &[(&str, &str)]) -> RequestBuilder {
        #[expect(
            clippy::disallowed_methods,
            reason = "a form leaves only to a SecretUrl, which refuses plain HTTP to another machine"
        )]
        http.post(self.as_str()).form(form)
    }
}

/// `request` to a `SecretUrl`, with `token` as its bearer token when there is one.
fn with_token(request: RequestBuilder, token: Option<&str>) -> RequestBuilder {
    match token {
        #[expect(
            clippy::disallowed_methods,
            reason = "a token leaves only to a SecretUrl, which refuses plain HTTP to another machine"
        )]
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

impl SecretUrl<String> {
    pub(crate) fn named(url: &str) -> Result<Self, InTheClear> {
        Self::check(url.to_string())
    }
}

impl SecretUrl {
    pub(crate) fn into_web_url(self) -> WebUrl {
        self.0
    }
}

impl<U: fmt::Display> fmt::Display for SecretUrl<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a request for `path` goes on the server at `url`: under the path of `url`, with its
/// query, as genai's OpenAI adapter builds its requests too.
pub(crate) fn under(url: &str, path: &str) -> Result<String> {
    let mut url = Url::parse(url)
        .with_context(|| format!("{url} is not a web address like https://example.org"))?;
    let joined = format!(
        "{}/{}",
        url.path().trim_end_matches('/'),
        path.trim_start_matches('/')
    );
    url.set_path(&joined);
    Ok(url.into())
}

/// Whether `a` and `b` are the same web address, however each was typed or saved.
pub fn same_url(a: &str, b: &str) -> bool {
    a == b || matches!((WebUrl::parse(a), WebUrl::parse(b)), (Ok(a), Ok(b)) if a == b)
}

/// Says that `url` would carry the API key unencrypted, and how to reach the API safely.
pub fn api_key_unencrypted(url: &str) -> String {
    format!(
        "{url} uses plain HTTP to another machine, which would send the API key unencrypted\n\
         Use https://, or reach the API through this machine, such as at http://localhost \
         through an SSH tunnel"
    )
}

fn on_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// `builder` for the server at `url`. A server on this machine is reached without a proxy from
/// `HTTP_PROXY` and the like, which could not reach it there and, over plain HTTP, would get
/// what is sent unencrypted.
pub(crate) fn for_server(builder: ClientBuilder, url: &str) -> ClientBuilder {
    if Url::parse(url.trim()).is_ok_and(|url| on_this_machine(&url)) {
        builder.no_proxy()
    } else {
        builder
    }
}

pub(crate) fn client<U: AsRef<str>>(url: &SecretUrl<U>, timeout: Duration) -> Result<Client> {
    for_server(
        Client::builder()
            .user_agent(concat!("fair-witness/", env!("CARGO_PKG_VERSION")))
            .timeout(timeout)
            .redirect(redirects()),
        url.as_str(),
    )
    .build()
    .with_context(|| format!("could not set up a client for {}", url.as_str()))
}

/// Follows a redirect to plain HTTP only from this machine to this machine. A 307 or 308 sends
/// the form along, with a password or token in it, and the proxy setting of the client was chosen
/// for where the request started.
fn redirects() -> Policy {
    Policy::custom(|attempt| {
        let from_here = attempt.previous().first().is_some_and(on_this_machine);
        let to = attempt.url();
        if to.scheme() == "http" && !(from_here && on_this_machine(to)) {
            let refusal = format!("refused to follow a redirect to {to} over plain HTTP");
            attempt.error(refusal)
        } else {
            Policy::default().redirect(attempt)
        }
    })
}

/// Whether sending a request again may change the failure `status`. OpenAI's SDK sends a request
/// again after 408 Request Timeout, 409 Conflict and 429 Too Many Requests, which a busy API
/// answers. A gateway often passes on a model's failure as a plain 500, so all of 5xx count.
pub(crate) fn may_go_away(status: StatusCode) -> bool {
    let busy = [
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::CONFLICT,
        StatusCode::TOO_MANY_REQUESTS,
    ];
    status.is_server_error() || busy.contains(&status)
}

/// The forms of a date in HTTP, always in GMT: the one in use, then two obsolete ones that
/// recipients must still accept.
const HTTP_DATES: [&str; 3] = [
    "%a, %d %b %Y %H:%M:%S GMT",
    "%A, %d-%b-%y %H:%M:%S GMT",
    "%a %b %e %H:%M:%S %Y",
];

/// Reads the wait from the `Retry-After` header, in seconds or as a date, or else from a body
/// such as Aqueduct's, whose message ends in "(Retry after 4s)".
pub(crate) fn retry_after(header: Option<&str>, body: &str) -> Option<Duration> {
    let from_header = header.and_then(|value| {
        let value = value.trim();
        if let Ok(seconds) = value.parse() {
            return wait(seconds);
        }
        // A date that seems to have passed, such as when the clocks differ, gives no hint, so
        // that the waits grow as without one instead of the retries going out at once.
        Duration::try_from(http_date(value)?.duration_since(Timestamp::now())).ok()
    });
    from_header.or_else(|| {
        let body = body.to_ascii_lowercase();
        let (_, rest) = body.split_once("retry after ")?;
        let number = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let (seconds, unit) = rest.split_at(number);
        if !unit.starts_with('s') {
            return None;
        }
        wait(seconds.parse().ok()?)
    })
}

fn http_date(value: &str) -> Option<Timestamp> {
    let date = HTTP_DATES
        .iter()
        .find_map(|format| DateTime::strptime(format, value).ok())?;
    Some(date.to_zoned(TimeZone::UTC).ok()?.timestamp())
}

/// A wait of `seconds`, or none for a negative one. One too long for a `Duration` stays too
/// long to wait for.
fn wait(seconds: f64) -> Option<Duration> {
    (seconds >= 0.0).then(|| Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{Reply, fake_model, redirect};

    #[test]
    fn sends_secrets_over_plain_http_only_to_this_machine() {
        assert_eq!(
            [
                "https://models.example.org/v1",
                "models.example.org/v1",
                "http://127.0.0.1:8080/v1",
                "http://LOCALHOST:1234",
                "http://[::1]:9/v1",
                "http://models.example.org/v1",
                "http://10.0.0.5:8080/v1",
                "HTTP://Models.Example.org",
                "http://127.0.0.1@models.example.org/v1",
                "http://models.example.org\\@127.0.0.1/v1",
                "http://localhost.example.org",
            ]
            .map(|url| SecretUrl::named(url).is_err()),
            [
                false, false, false, false, false, true, true, true, true, true, true
            ]
        );
    }

    #[test]
    fn reads_web_addresses_as_typed() {
        assert_eq!(
            [
                "damap.it.tuwien.ac.at",
                " http://localhost:8085/ ",
                "https://aqueduct.ai.datalab.tuwien.ac.at/v1/",
                "http://[::1]:11434/v1",
                "http://gpu-box:11434/v1",
                "HTTPS://Models.Example.org:443//",
                "https://api.example.org/v1/?api-version=1/",
                "http://localhost:11434/v1/#tag",
                "gpu-box/v1?next=https://example.org",
            ]
            .map(|input| WebUrl::parse(input).unwrap().to_string()),
            [
                "https://damap.it.tuwien.ac.at",
                "http://localhost:8085",
                "https://aqueduct.ai.datalab.tuwien.ac.at/v1",
                "http://[::1]:11434/v1",
                "http://gpu-box:11434/v1",
                "https://models.example.org",
                "https://api.example.org/v1?api-version=1/",
                "http://localhost:11434/v1",
                "https://gpu-box/v1?next=https://example.org",
            ]
        );
    }

    #[test]
    fn rejects_what_is_not_a_web_address() {
        assert_eq!(
            [
                "",
                "ftp://example.org",
                "https://",
                "http://models example.org"
            ]
            .map(|input| WebUrl::parse(input).unwrap_err().to_string()),
            [
                " is not a web address like https://example.org",
                "ftp://example.org is not a web address like https://example.org",
                "https:// is not a web address like https://example.org",
                "http://models example.org is not a web address like https://example.org",
            ]
        );
    }

    #[test]
    fn compares_web_addresses_however_they_were_typed() {
        assert_eq!(
            [
                ("https://api.example.org/v1", "https://api.example.org/v1/"),
                ("api.example.org/v1", "HTTPS://API.example.org:443/v1"),
                ("not a web address", "not a web address"),
                ("https://api.example.org/v1", "https://api.example.org/v2"),
                ("http://api.example.org/v1", "https://api.example.org/v1"),
                (
                    "https://api.example.org/v1",
                    "https://api.example.org/v1?key=1"
                ),
                (
                    "https://api.example.org/v1?key=1",
                    "https://api.example.org/v1?key=1/"
                ),
                ("not a web address", "not a web address/"),
                // Requests for both go to /v1/chat/completions?key=1.
                (
                    "https://api.example.org/v1/?key=1",
                    "https://api.example.org/v1?key=1"
                ),
                (
                    "http://localhost:11434/v1#tag",
                    "http://localhost:11434/v1/"
                ),
            ]
            .map(|(a, b)| same_url(a, b)),
            [
                true, true, true, false, false, false, false, false, true, true
            ]
        );
    }

    #[tokio::test]
    async fn follows_a_redirect_to_plain_http_only_on_this_machine() {
        let (url, server) = fake_model(vec![
            redirect("http://login.example.org/token"),
            redirect("/v1/token"),
            Reply::from(json!({})),
        ]);
        let http = client(&SecretUrl::named(&url).unwrap(), Duration::from_secs(5)).unwrap();
        let login = json!({ "password": "user" });

        let refused = http.post(&url).json(&login).send().await.unwrap_err();
        let followed = http.post(&url).json(&login).send().await.unwrap();

        assert_eq!(
            format!("{:#}", anyhow::Error::new(refused)),
            format!(
                "error following redirect for url ({url}): refused to follow a redirect to \
                 http://login.example.org/token over plain HTTP"
            )
        );
        assert!(followed.status().is_success());
        let requests = server.join().unwrap();
        assert!(
            requests[2].0.starts_with("POST /v1/token "),
            "{}",
            requests[2].0
        );
        assert_eq!(requests[2].1, login);
    }

    #[test]
    fn reads_the_wait_from_the_header_or_else_the_body() {
        let aqueduct = r#"{"error": {"message": "Rate limit exceeded. Request limit (12.5/min) (Retry after 44s).", "type": "rate_limit_error"}}"#;
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(retry_after(Some("3"), aqueduct), secs(3));
        assert_eq!(retry_after(Some("soon"), aqueduct), secs(44));
        assert_eq!(retry_after(None, aqueduct), secs(44));
        assert_eq!(retry_after(None, "Retry after 2 minutes"), None);
        assert_eq!(retry_after(None, "Too many requests"), None);
        assert_eq!(
            retry_after(Some("18446744073709551616"), ""),
            Some(Duration::MAX)
        );
        assert_eq!(
            retry_after(None, "Retry after 99999999999999999999s"),
            Some(Duration::MAX)
        );
        assert_eq!(retry_after(Some("-1"), aqueduct), secs(44));
        assert_eq!(retry_after(Some("Sun, 06 Nov 1994 08:49:37 GMT"), ""), None);
        let in_a_minute = (Timestamp::now() + Duration::from_secs(60)).to_zoned(TimeZone::UTC);
        for format in HTTP_DATES {
            let date = in_a_minute.strftime(format).to_string();
            let wait = retry_after(Some(&date), "").unwrap();
            assert!(
                wait > secs(58).unwrap() && wait <= secs(60).unwrap(),
                "{date}: {wait:?}"
            );
        }
    }

    #[test]
    fn reads_dates_in_each_form_http_allows() {
        let date: Timestamp = "1994-11-06T08:49:37Z".parse().unwrap();
        for value in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(http_date(value), Some(date), "{value}");
        }
    }
}
