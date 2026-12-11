use crate::{config::Config, model::Control, provider::RequestReply, server, sessions::archive};
use anyhow::{Result, ensure};
use reqwest::{Client, RequestBuilder};
use serde::de::DeserializeOwned;

pub struct Api<'a> {
    http: Client,
    url: String,
    token: &'a str,
}

impl<'a> Api<'a> {
    pub fn new(config: &'a Config) -> Result<Self> {
        Ok(Self {
            http: server::http_client()?,
            url: format!("http://{}", config.listen),
            token: &config.control_token,
        })
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{}{path}", self.url))
            .bearer_auth(self.token)
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.url))
            .bearer_auth(self.token)
    }

    pub fn control(&self, action: Control) -> RequestBuilder {
        self.post("/control").json(&action)
    }

    pub fn respond(&self, reply: RequestReply) -> RequestBuilder {
        self.post("/control/respond").json(&reply)
    }

    pub fn set_archived(&self, session: String, archived: bool) -> RequestBuilder {
        self.post(archive::PATH)
            .json(&archive::Change { session, archived })
    }

    pub fn delete_session(
        &self,
        session: String,
        decision: crate::sessions::delete::Decision,
    ) -> RequestBuilder {
        use crate::sessions::delete::{PATH, Request};
        self.post(PATH)
            .json(&Request { session, decision })
            .timeout(std::time::Duration::from_secs(60))
    }
}

pub async fn body(request: RequestBuilder) -> Result<String> {
    let response = request.send().await?;
    let status = response.status();
    let body = response.text().await?;
    ensure!(status.is_success(), "orb returned {status}: {body}");
    Ok(body)
}

pub async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    Ok(serde_json::from_str(&body(request).await?)?)
}
