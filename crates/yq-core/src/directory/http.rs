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
    ChallengeReply, ChallengeRequest, DeviceRow, DevicesReply, LookupReply, PublishRequest,
    REGISTRATION_CODE_HEADER, RegisterReply, RegisterRequest, RelayReply, SignedHeaders,
    sign_headers,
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
        })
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
    /// four signature headers. Rejects any non-2xx status.
    async fn send_signed(
        &self,
        secret: &SecretKey,
        method: &str,
        path: &str,
        body_bytes: Vec<u8>,
    ) -> Result<reqwest::Response, DirectoryError> {
        let nonce = Self::fresh_nonce()?;
        let signed = sign_headers(secret, method, path, &body_bytes, Self::unix_ms(), &nonce);
        self.send_with_headers(method, path, &signed, body_bytes)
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

    /// POSTs `body` as JSON and decodes the JSON reply; `header` carries the
    /// registration code (ruling R-2A-4).
    async fn post_json<Body: Serialize, Reply: DeserializeOwned>(
        &self,
        path: &str,
        body: &Body,
        header: (&'static str, &str),
    ) -> Result<Reply, DirectoryError> {
        let body_bytes =
            serde_json::to_vec(body).map_err(|e| DirectoryError::Http(e.to_string()))?;
        let url = format!("{}{path}", self.base_url);
        let response = self
            .client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(header.0, header.1)
            .body(body_bytes)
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
            let reply: ChallengeReply = self
                .post_json(&challenge_path, &request, (REGISTRATION_CODE_HEADER, code))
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
            let reply: DevicesReply = self
                .get_signed(&secret, &format!("{API_PREFIX}/devices"))
                .await?;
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
}
