use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::dmp::RdaDmp;
use crate::net::{self, SecretUrl, WebUrl};

const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceConfig {
    pub(crate) issuer: String,
    #[serde(rename = "clientID")]
    pub(crate) client_id: String,
    pub(crate) scope: String,
    pub(crate) app_title: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DmpListItem {
    pub id: i64,
    pub(crate) title: Option<String>,
    pub project: Option<DmpProject>,
    pub modified: Option<String>,
}

/// The research project a DMP in DAMAP's list is for, which `DmpListItem::name` can show.
#[derive(Debug, Deserialize)]
pub struct DmpProject {
    pub(crate) title: Option<String>,
}

impl DmpListItem {
    pub fn name(&self) -> Option<&str> {
        let project = self.project.as_ref().and_then(|p| p.title.as_deref());
        first_title([project, self.title.as_deref()])
    }
}

/// What the RDA export writes for a DMP or project without a title, which the list leaves empty.
const UNTITLED: [&str; 2] = ["Untitled DMP", "Untitled Project"];

/// The project's title, or else the DMP's, so that the list and a downloaded DMP name it alike.
pub(crate) fn first_title(titles: [Option<&str>; 2]) -> Option<&str> {
    titles
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty() && !UNTITLED.contains(title))
}

pub struct Damap {
    http: Client,
    url: SecretUrl,
    access_token: Option<String>,
}

impl Damap {
    /// DAMAP at `url`, unless it uses plain HTTP to another machine, where anyone along the way
    /// could read the login.
    pub fn new(url: &WebUrl) -> Result<Self> {
        let Ok(url) = url.for_secrets() else {
            bail!(
                "{url} uses plain HTTP to another machine, which would send the DAMAP login \
                 unencrypted\nUse DAMAP's https:// address, or a DAMAP on this machine, such as \
                 http://localhost:8085"
            );
        };
        Ok(Self {
            http: net::client(&url, TIMEOUT)?,
            url,
            access_token: None,
        })
    }

    pub fn url(&self) -> &str {
        self.url.as_str()
    }

    pub(crate) fn set_access_token(&mut self, token: String) {
        self.access_token = Some(token);
    }

    pub async fn instance_config(&self) -> Result<InstanceConfig> {
        let response = send(
            self.http.get(net::under(self.url.as_str(), "/api/config")?),
            "/api/config",
        )
        .await
        .with_context(|| format!("could not reach {}", self.url))?;
        if !response.status().is_success() {
            bail!(
                "{} answered {} on /api/config; is this DAMAP?",
                self.url,
                response.status()
            );
        }
        response
            .json()
            .await
            .with_context(|| format!("{} does not look like DAMAP", self.url))
    }

    pub async fn list_dmps(&self) -> Result<Vec<DmpListItem>> {
        let path = "/api/dmps/list";
        read_json(self.get(path).await?, path).await
    }

    /// DMP `id` as DAMAP's RDA export gives it, `{"dmp": {...}, "id": "<id>"}`, which DAMAP
    /// has since version 5.0.
    pub(crate) async fn rda_dmp(&self, id: i64) -> Result<RdaDmp> {
        let path = format!("/api/rda/dmps/{id}");
        let response = self.get(&path).await?;
        if response.status() == StatusCode::NOT_FOUND {
            bail!(
                "DAMAP has no DMP #{id}\nIf it was deleted, choose another DMP with \
                 `fair-witness setup` or `--dmp`. A DAMAP older than 5.0 has no RDA export, \
                 which fair-witness needs, so ask the people who run it to update it."
            );
        }
        let document: serde_json::Value = read_json(response, &path).await?;
        RdaDmp::try_from(document)
            .with_context(|| format!("DAMAP did not answer with DMP #{id} as RDA JSON"))
    }

    async fn get(&self, path: &str) -> Result<Response> {
        let request = self
            .url
            .get(&self.http, path, self.access_token.as_deref())?;
        send(request, path)
            .await
            .with_context(|| format!("request to {path} failed"))
    }
}

async fn send(request: RequestBuilder, path: &str) -> reqwest::Result<Response> {
    let sent = Instant::now();
    let response = request.send().await;
    let elapsed_ms = sent.elapsed().as_millis();
    match &response {
        Ok(response) => {
            tracing::debug!(path, status = %response.status(), elapsed_ms, "DAMAP answered")
        }
        Err(e) => tracing::warn!(path, elapsed_ms, "DAMAP could not be reached: {e}"),
    }
    response
}

async fn read_json<T: DeserializeOwned>(response: Response, path: &str) -> Result<T> {
    match response.status() {
        status if status.is_success() => response
            .json()
            .await
            .with_context(|| format!("unexpected response from {path}")),
        StatusCode::UNAUTHORIZED => bail!(
            "DAMAP rejected the login token on {path}; log in again with `fair-witness setup`"
        ),
        StatusCode::FORBIDDEN => bail!(
            "the DAMAP login has no access to {path}; choose another DMP or log in as another \
             user with `fair-witness setup`"
        ),
        status => bail!("{path} failed with {status}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::{failure, fake_model};

    #[tokio::test]
    async fn asks_under_the_path_and_with_the_query_of_its_address() {
        let instance = json!({
            "issuer": "http://localhost/realms/damap",
            "clientID": "damap",
            "scope": "openid"
        });
        let (url, server) = fake_model(vec![instance, json!([])]);
        let damap = Damap::new(&WebUrl::parse(&format!("{url}/?tenant=team")).unwrap()).unwrap();

        damap.instance_config().await.unwrap();
        damap.list_dmps().await.unwrap();

        let requests = server.join().unwrap();
        let lines: Vec<&str> = requests
            .iter()
            .map(|(head, _)| head.lines().next().unwrap_or_default())
            .collect();
        assert_eq!(
            (damap.url(), lines),
            (
                format!("{url}?tenant=team").as_str(),
                vec![
                    "GET /v1/api/config?tenant=team HTTP/1.1",
                    "GET /v1/api/dmps/list?tenant=team HTTP/1.1"
                ]
            )
        );
    }

    #[tokio::test]
    async fn says_why_damap_refused_each_request() {
        let (url, server) = fake_model(vec![
            failure("401 Unauthorized", "expired"),
            failure("403 Forbidden", "not yours"),
            failure("404 Not Found", ""),
            failure("404 Not Found", ""),
        ]);
        let damap = Damap::new(&WebUrl::parse(&url).unwrap()).unwrap();

        let rejected = damap.rda_dmp(3).await.unwrap_err();
        let refused = damap.rda_dmp(3).await.unwrap_err();
        let missing = damap.rda_dmp(3).await.unwrap_err();
        let no_list = damap.list_dmps().await.unwrap_err();

        let requests = server.join().unwrap();
        assert_eq!(
            requests[0].0.lines().next(),
            Some("GET /v1/api/rda/dmps/3 HTTP/1.1")
        );
        assert_eq!(
            [
                rejected.to_string(),
                refused.to_string(),
                missing.to_string(),
                no_list.to_string()
            ],
            [
                "DAMAP rejected the login token on /api/rda/dmps/3; log in again with \
                 `fair-witness setup`",
                "the DAMAP login has no access to /api/rda/dmps/3; choose another DMP or log in \
                 as another user with `fair-witness setup`",
                "DAMAP has no DMP #3\nIf it was deleted, choose another DMP with \
                 `fair-witness setup` or `--dmp`. A DAMAP older than 5.0 has no RDA export, \
                 which fair-witness needs, so ask the people who run it to update it.",
                "/api/dmps/list failed with 404 Not Found"
            ]
        );
    }
}
