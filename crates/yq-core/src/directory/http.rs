//! HTTP implementation of the [`Directory`] trait over reqwest.
//!
//! Every call builds its URL from [`API_PREFIX`], serializes a JSON body,
//! signs it with a fresh nonce and timestamp ([`sign_headers`]) and sends the
//! four `X-YQ-*` headers; a non-2xx status maps to
//! [`DirectoryError::Status`]. Register signs the challenge bytes instead of
//! its own JSON (ruling R-2A-10). No retries: the heartbeat caller retries
//! naturally every 30 s.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh::{EndpointAddr, SecretKey};
use reqwest::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::proto::{
    ACCOUNT_TOKEN_HEADER, AccountAuthReply, AccountBindDeviceRequest, AccountDeviceMetaRequest,
    AccountLoginRequest, AccountRegisterRequest, ChallengeReply, ChallengeRequest, DeviceRow,
    DevicesReply, LookupReply, PublishRequest, REGISTRATION_CODE_HEADER, RegisterReply,
    RegisterRequest, RelayReply, SignedHeaders, sign_headers,
};
use super::{API_PREFIX, Directory, DirectoryError};

/// Every request times out after ten seconds; the heartbeat retries.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct HttpDirectory {
    base_url: String,
    client: Client,
    /// The server's registration code; it rides the challenge step's
    /// `X-YQ-Reg` header (ruling R-2A-4).
    registration_code: String,
    /// Optional account session token (`X-YQ-Account`) sent on `/devices/challenge`,
    /// `/devices`, and account endpoints.
    account_token: Option<String>,
}

impl HttpDirectory {
    pub fn new(base_url: &str, registration_code: &str) -> Result<Self, DirectoryError> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| DirectoryError::Config(e.to_string()))?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            client,
            registration_code: registration_code.to_string(),
            account_token: None,
        })
    }

    /// Attaches an account session token (`X-YQ-Account`) sent on challenge
    /// and device-list requests.
    pub fn with_account_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        if token.trim().is_empty() {
            self.account_token = None;
        } else {
            self.account_token = Some(token);
        }
        self
    }

    /// Attaches an optional account session token.
    pub fn with_optional_account_token(mut self, token: Option<String>) -> Self {
        self.account_token = token.filter(|t| !t.trim().is_empty());
        self
    }

    /// Current wall-clock time in unix milliseconds.
    fn unix_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// A fresh 16-byte nonce for one request's signature.
    fn fresh_nonce() -> Result<[u8; 16], DirectoryError> {
        let mut nonce = [0u8; 16];
        getrandom::getrandom(&mut nonce).map_err(|e| DirectoryError::Http(e.to_string()))?;
        Ok(nonce)
    }

    /// Signs `body_bytes` (empty for a GET) and sends the request with the
    /// four signature headers and optional extra headers. Rejects any non-2xx status.
    async fn send_signed(
        &self,
        secret: &SecretKey,
        method: &str,
        path: &str,
        body_bytes: Vec<u8>,
    ) -> Result<reqwest::Response, DirectoryError> {
        self.send_signed_with_extra(secret, method, path, body_bytes, &[])
            .await
    }

    async fn send_signed_with_extra(
        &self,
        secret: &SecretKey,
        method: &str,
        path: &str,
        body_bytes: Vec<u8>,
        extra_headers: &[(&'static str, &str)],
    ) -> Result<reqwest::Response, DirectoryError> {
        let nonce = Self::fresh_nonce()?;
        let signed = sign_headers(secret, method, path, &body_bytes, Self::unix_ms(), &nonce);
        self.send_with_headers_extra(method, path, &signed, body_bytes, extra_headers)
            .await
    }

    /// Sends `wire` with the given signature headers (`X-YQ-Id`/`-Ts`/
    /// `-Nonce`/`-Sig`). Rejects any non-2xx status. The client speaks only
    /// GET and POST: any other method is refused (`Config`) instead of
    /// silently going out as a GET whose signature names a different verb
    /// (the server lane's Task 6 review, Should-fix 1).
    async fn send_with_headers(
        &self,
        method: &str,
        path: &str,
        signed: &SignedHeaders,
        wire: Vec<u8>,
    ) -> Result<reqwest::Response, DirectoryError> {
        self.send_with_headers_extra(method, path, signed, wire, &[])
            .await
    }

    async fn send_with_headers_extra(
        &self,
        method: &str,
        path: &str,
        signed: &SignedHeaders,
        wire: Vec<u8>,
        extra_headers: &[(&'static str, &str)],
    ) -> Result<reqwest::Response, DirectoryError> {
        let url = format!("{}{path}", self.base_url);
        let mut request = match method {
            "POST" => self.client.post(&url),
            "GET" => self.client.get(&url),
            other => {
                return Err(DirectoryError::Config(format!(
                    "the directory client speaks only GET and POST, not {other:?}"
                )));
            }
        };
        request = request
            .header("X-YQ-Id", &signed.id)
            .header("X-YQ-Ts", signed.ts_unix_ms.to_string())
            .header("X-YQ-Nonce", &signed.nonce_b64)
            .header("X-YQ-Sig", &signed.signature_b64);
        for &(name, value) in extra_headers {
            request = request.header(name, value);
        }
        if !wire.is_empty() {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(wire);
        }
        let response = request
            .send()
            .await
            .map_err(|e| DirectoryError::Http(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        Ok(response)
    }

    /// POSTs `body` as JSON with optional headers and decodes the JSON reply.
    async fn post_json_headers<Body: Serialize, Reply: DeserializeOwned>(
        &self,
        path: &str,
        body: &Body,
        headers: &[(&'static str, &str)],
    ) -> Result<Reply, DirectoryError> {
        let response = self.post_json_raw(path, body, headers).await?;
        response
            .json::<Reply>()
            .await
            .map_err(|e| DirectoryError::Decode(e.to_string()))
    }

    /// POSTs `body` as JSON with optional headers and returns the successful response.
    async fn post_json_raw<Body: Serialize>(
        &self,
        path: &str,
        body: &Body,
        headers: &[(&'static str, &str)],
    ) -> Result<reqwest::Response, DirectoryError> {
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| DirectoryError::Http(e.to_string()))?;
        let url = format!("{}{path}", self.base_url);
        let mut req = self
            .client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes);
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        let response = req
            .send()
            .await
            .map_err(|e| DirectoryError::Http(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        Ok(response)
    }

    /// POSTs an empty body with headers (e.g., logout / unbind) and rejects non-2xx.
    async fn post_empty_headers(
        &self,
        path: &str,
        headers: &[(&'static str, &str)],
    ) -> Result<(), DirectoryError> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.client.post(&url);
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        let response = req
            .send()
            .await
            .map_err(|e| DirectoryError::Http(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        Ok(())
    }

    /// GETs `path` with custom headers and decodes JSON.
    async fn get_json_headers<Reply: DeserializeOwned>(
        &self,
        path: &str,
        headers: &[(&'static str, &str)],
    ) -> Result<Reply, DirectoryError> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.client.get(&url);
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        let response = req
            .send()
            .await
            .map_err(|e| DirectoryError::Http(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        response
            .json::<Reply>()
            .await
            .map_err(|e| DirectoryError::Decode(e.to_string()))
    }

    /// Signed GET that decodes a JSON reply.
    async fn get_signed<Reply: DeserializeOwned>(
        &self,
        secret: &SecretKey,
        path: &str,
    ) -> Result<Reply, DirectoryError> {
        let response = self.send_signed(secret, "GET", path, Vec::new()).await?;
        response
            .json::<Reply>()
            .await
            .map_err(|e| DirectoryError::Decode(e.to_string()))
    }
}

impl Directory for HttpDirectory {
    fn register(
        &self,
        secret: &SecretKey,
        name: &str,
        platform: &str,
        registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<String, DirectoryError>> + Send + '_>> {
        // The boxed future borrows only `self` (the trait's `'_`), so every
        // argument is owned inside it.
        let secret = secret.clone();
        let name = name.to_string();
        let platform = platform.to_string();
        let registration_code = registration_code.to_string();
        Box::pin(async move {
            // Step 1: the challenge. The registration code rides the
            // `X-YQ-Reg` header (ruling R-2A-4); a wrong code and an unknown
            // key reach us as the same 401, so one message covers both.
            let challenge_path = format!("{API_PREFIX}/devices/challenge");
            let request = ChallengeRequest {
                public_key: secret.public().to_string(),
            };
            let code = if registration_code.is_empty() {
                &self.registration_code
            } else {
                &registration_code
            };
            let mut headers: Vec<(&'static str, &str)> = Vec::with_capacity(2);
            if !code.is_empty() {
                headers.push((REGISTRATION_CODE_HEADER, code));
            }
            if let Some(token) = self.account_token.as_deref() {
                headers.push((ACCOUNT_TOKEN_HEADER, token));
            }
            let reply: ChallengeReply = self
                .post_json_headers(&challenge_path, &request, &headers)
                .await?;
            // Step 2 (ruling R-2A-10): the register POST carries the four
            // signed headers like every other call — the signature covers the
            // challenge bytes, the body is the JSON enrolment data.
            let register_path = format!("{API_PREFIX}/devices");
            let challenge = STANDARD
                .decode(&reply.challenge_b64)
                .map_err(|e| DirectoryError::Decode(e.to_string()))?;
            let nonce = Self::fresh_nonce()?;
            let signed = sign_headers(
                &secret,
                "POST",
                &register_path,
                &challenge,
                Self::unix_ms(),
                &nonce,
            );
            let request = RegisterRequest {
                public_key: secret.public().to_string(),
                name,
                platform,
                challenge_b64: reply.challenge_b64,
            };
            let body =
                serde_json::to_vec(&request).map_err(|e| DirectoryError::Http(e.to_string()))?;
            let response = self
                .send_with_headers("POST", &register_path, &signed, body)
                .await?;
            let reply: RegisterReply = response
                .json()
                .await
                .map_err(|e| DirectoryError::Decode(e.to_string()))?;
            Ok(reply.short_id)
        })
    }

    fn publish(
        &self,
        secret: &SecretKey,
        addr: &EndpointAddr,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        let addr = addr.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/addresses");
            let body = serde_json::to_vec(&PublishRequest {
                endpoint_addr: addr,
            })
            .map_err(|e| DirectoryError::Http(e.to_string()))?;
            // The reply is an empty 2xx (the heartbeat's ack).
            self.send_signed(&secret, "POST", &path, body).await?;
            Ok(())
        })
    }

    fn lookup(
        &self,
        secret: &SecretKey,
        short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<LookupReply, DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        let short_id = short_id.to_string();
        Box::pin(async move {
            self.get_signed(&secret, &format!("{API_PREFIX}/lookup/{short_id}"))
                .await
        })
    }

    fn devices(
        &self,
        secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/devices");
            let response = match self.account_token.as_deref() {
                Some(token) => {
                    self.send_signed_with_extra(
                        &secret,
                        "GET",
                        &path,
                        Vec::new(),
                        &[(ACCOUNT_TOKEN_HEADER, token)],
                    )
                    .await?
                }
                None => self.send_signed(&secret, "GET", &path, Vec::new()).await?,
            };
            let reply: DevicesReply = response
                .json()
                .await
                .map_err(|e| DirectoryError::Decode(e.to_string()))?;
            Ok(reply.devices)
        })
    }

    fn relay(
        &self,
        secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        Box::pin(async move {
            let reply: RelayReply = self
                .get_signed(&secret, &format!("{API_PREFIX}/relay"))
                .await?;
            Ok(reply.relay_url)
        })
    }

    fn account_register(
        &self,
        username: &str,
        password: &str,
        registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        let username = username.to_string();
        let password = password.to_string();
        let registration_code = registration_code.to_string();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/register");
            let code = if registration_code.is_empty() {
                &self.registration_code
            } else {
                &registration_code
            };
            let body = AccountRegisterRequest { username, password };
            self.post_json_headers(&path, &body, &[(REGISTRATION_CODE_HEADER, code)])
                .await
        })
    }

    fn account_login(
        &self,
        username: &str,
        password: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        let username = username.to_string();
        let password = password.to_string();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/login");
            let body = AccountLoginRequest { username, password };
            self.post_json_headers(&path, &body, &[]).await
        })
    }

    fn account_logout(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        let token = token.to_string();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/logout");
            self.post_empty_headers(&path, &[(ACCOUNT_TOKEN_HEADER, &token)])
                .await
        })
    }

    fn account_devices(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        let token = token.to_string();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/devices");
            let reply: DevicesReply = self
                .get_json_headers(&path, &[(ACCOUNT_TOKEN_HEADER, &token)])
                .await?;
            Ok(reply.devices)
        })
    }

    fn account_bind_device(
        &self,
        secret: &SecretKey,
        token: &str,
        req: &AccountBindDeviceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        let token = token.to_string();
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/devices/bind");
            let body = serde_json::to_vec(&req).map_err(|e| DirectoryError::Http(e.to_string()))?;
            let response = self
                .send_signed_with_extra(
                    &secret,
                    "POST",
                    &path,
                    body,
                    &[(ACCOUNT_TOKEN_HEADER, &token)],
                )
                .await?;
            response
                .json::<DeviceRow>()
                .await
                .map_err(|e| DirectoryError::Decode(e.to_string()))
        })
    }

    fn account_unbind_device(
        &self,
        token: &str,
        short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        let token = token.to_string();
        let short_id = short_id.to_string();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/devices/{short_id}/unbind");
            self.post_empty_headers(&path, &[(ACCOUNT_TOKEN_HEADER, &token)])
                .await
        })
    }

    fn account_update_device_meta(
        &self,
        token: &str,
        short_id: &str,
        req: &AccountDeviceMetaRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        let token = token.to_string();
        let short_id = short_id.to_string();
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/account/devices/{short_id}/meta");
            self.post_json_headers(&path, &req, &[(ACCOUNT_TOKEN_HEADER, &token)])
                .await
        })
    }
}
