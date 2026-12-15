//! Headless half of desktop login. The application opens `start_url` and
//! intercepts the main-frame callback; neither operation belongs in the engine.
use super::{Endpoint, ResponseBody, Result, b64, c, checked, fixed, w};
use anyhow::{Context, ensure};
use reqwest::Method;
use sha2::{Digest, Sha256};
use url::Url;

pub enum Provider { Apple, Google }

pub struct WebLogin {
    endpoint: Endpoint,
    start: Url,
    verifier: String,
}

impl WebLogin {
    pub fn begin(endpoint: Endpoint, provider: Provider) -> Result<Self> {
        Self::start(endpoint, provider, false)
    }

    pub fn begin_reauth(endpoint: Endpoint, provider: Provider) -> Result<Self> {
        Self::start(endpoint, provider, true)
    }

    fn start(endpoint: Endpoint, provider: Provider, reauth: bool) -> Result<Self> {
        let verifier = b64(c::random_bytes::<32>()?);
        let challenge = b64(Sha256::digest(verifier.as_bytes()));
        let mut start = endpoint.base.join("v2/auth/web/start")?;
        let provider = match provider { Provider::Apple => "apple", Provider::Google => "google" };
        start.query_pairs_mut().append_pair("provider", provider)
            .append_pair("challenge", &challenge).append_pair("return", "desktop");
        if reauth { start.query_pairs_mut().append_pair("purpose", "reauth"); }
        Ok(Self { endpoint, start, verifier })
    }

    pub fn start_url(&self) -> &Url { &self.start }

    pub fn accepts_callback(&self, callback: &Url) -> bool {
        self.callback_code(callback).is_ok()
    }

    fn callback_code<'a>(&self, callback: &'a Url) -> Result<&'a str> {
        ensure!(callback.origin() == self.endpoint.base.origin()
            && callback.username().is_empty() && callback.password().is_none()
            && callback.path() == "/v2/auth/web/done" && callback.query().is_none(), "unexpected login callback");
        let code = callback.fragment().and_then(|f| f.strip_prefix("code=")).context("missing login code")?;
        fixed::<32>(code)?;
        Ok(code)
    }

    pub async fn finish(self, callback: &Url) -> Result<w::LoginResponse> {
        let code = self.callback_code(callback)?;
        let body = serde_json::json!({"loginCode": code, "verifier": self.verifier});
        let response = self.endpoint.req(Method::POST, "auth/web/finish").json(&body).send().await?;
        checked(response).await?.limited_json().await
    }

    pub async fn finish_reauth(self, callback: &Url) -> Result<w::WebReauthProof> {
        let code = self.callback_code(callback)?.to_owned();
        let body = w::WebReauthFinishRequest { reauth_code: code, verifier: self.verifier };
        let response = self.endpoint.req(Method::POST, "auth/web/reauth/finish").json(&body).send().await?;
        Ok(checked(response).await?.limited_json::<w::WebReauthFinishResponse>().await?.reauth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_never_appears_in_start_url_and_callback_is_origin_bound() -> Result<()> {
        let flow = WebLogin::begin(Endpoint::new("https://sync.example")?, Provider::Google)?;
        assert!(!flow.start_url().as_str().contains(&flow.verifier));
        let code = b64([7; 32]);
        let url = Url::parse(&format!("https://sync.example/v2/auth/web/done#code={code}"))?;
        assert_eq!(flow.callback_code(&url)?, code);
        let mut foreign = url.clone(); foreign.set_port(Some(8443)).unwrap();
        assert!(flow.callback_code(&foreign).is_err());
        let mut query = url; query.set_query(Some("code=untrusted"));
        assert!(flow.callback_code(&query).is_err());
        Ok(())
    }
}
