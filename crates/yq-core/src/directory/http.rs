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
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use iroh::{EndpointAddr, SecretKey};
use reqwest::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::proto::{
    ACCOUNT_TOKEN_HEADER, AccountAuthReply, AccountBindDeviceRequest, AccountDeviceMetaRequest,
    AccountLoginRequest, AccountRegisterRequest, ChallengeReply, ChallengeRequest,
    CreateShareReply, CreateShareRequest, DeviceRow, DevicesReply, GnbAccountRequest,
    GnbRoomRequest, LookupReply, PublishRequest, REGISTRATION_CODE_HEADER, RegisterReply,
    RegisterRequest, RelayReply, RevokeShareRequest, SignedHeaders, sign_headers,
};
use super::{API_PREFIX, Directory, DirectoryError};
use crate::gnb::GnbMeshLease;

// Only keep an error category. A reqwest display string can include a URL,
// and often omits the underlying DNS/TLS error needed by the settings UI.
fn request_failure(error: reqwest::Error) -> DirectoryError {
    use std::error::Error;
    if error.is_timeout() {
        return DirectoryError::Http("timeout".into());
    }
    let mut source = error.source();
    while let Some(cause) = source {
        let detail = cause.to_string().to_ascii_lowercase();
        if detail.contains("certificate") || detail.contains("tls handshake") {
            return DirectoryError::Http("tls".into());
        }
        if detail.contains("dns error")
            || detail.contains("failed to lookup address")
            || detail.contains("name resolution")
        {
            return DirectoryError::Http("dns".into());
        }
        source = cause.source();
    }
    DirectoryError::Http(
        if error.is_connect() {
            "connect"
        } else {
            "request"
        }
        .into(),
    )
}

/// Every request times out after ten seconds; the heartbeat retries.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Server challenge TTL (`120 s`), used to derive `server_now_ms` from `expires_unix_ms`.
const CHALLENGE_TTL_MS: u64 = 120_000;
/// Clock shift threshold (`10 s`) triggering a one-shot re-sign when a signed request gets `401`.
const RETRY_CLOCK_SHIFT_MS: u64 = 10_000;

pub struct HttpDirectory {
    base_url: String,
    client: Client,
    /// The server's registration code; it rides the challenge step's
    /// `X-YQ-Reg` header (ruling R-2A-4).
    registration_code: String,
    /// Optional account session token (`X-YQ-Account`) sent on `/devices/challenge`,
    /// `/devices`, and account endpoints.
    account_token: Option<String>,
    /// Observed `server_unix_ms - local_unix_ms` offset so client PCs whose
    /// OS clock drifted outside `±30 s` still sign valid anti-replay headers.
    clock_offset_ms: AtomicI64,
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
            registration_code: registration_code.trim().to_string(),
            account_token: None,
            clock_offset_ms: AtomicI64::new(0),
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

    /// Server-calibrated timestamp in unix milliseconds used for `X-YQ-Ts`.
    fn calibrated_unix_ms(&self) -> u64 {
        let local = Self::unix_ms() as i128;
        let offset = self.clock_offset_ms.load(Ordering::Relaxed) as i128;
        (local + offset).clamp(0, u64::MAX as i128) as u64
    }

    /// Updates `clock_offset_ms` from an authoritative server millisecond timestamp.
    /// Returns `true` if the offset shifted by at least [`RETRY_CLOCK_SHIFT_MS`].
    fn observe_server_unix_ms(&self, server_ms: u64, coarse_http_date: bool) -> bool {
        let local = Self::unix_ms() as i128;
        let next = (server_ms as i128 - local).clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        let prev = self.clock_offset_ms.load(Ordering::Relaxed);
        if coarse_http_date && prev != 0 && next.abs_diff(prev) < 2_000 {
            return false;
        }
        self.clock_offset_ms.store(next, Ordering::Relaxed);
        next.abs_diff(prev) >= RETRY_CLOCK_SHIFT_MS
    }

    /// Extracts the HTTP `Date` response header (if present) to calibrate server clock skew.
    fn observe_response_date(&self, headers: &reqwest::header::HeaderMap) -> bool {
        headers
            .get(reqwest::header::DATE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_imf_fixdate_ms)
            .is_some_and(|ms| self.observe_server_unix_ms(ms, true))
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
        let signed = sign_headers(
            secret,
            method,
            path,
            &body_bytes,
            self.calibrated_unix_ms(),
            &nonce,
        );
        let (response, shifted) = self
            .send_with_headers_raw(method, path, &signed, body_bytes.clone(), extra_headers)
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED && shifted {
            let retry_nonce = Self::fresh_nonce()?;
            let retry_signed = sign_headers(
                secret,
                method,
                path,
                &body_bytes,
                self.calibrated_unix_ms(),
                &retry_nonce,
            );
            return self
                .send_with_headers_extra(method, path, &retry_signed, body_bytes, extra_headers)
                .await;
        }
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        Ok(response)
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
        let (response, _) = self
            .send_with_headers_raw(method, path, signed, wire, extra_headers)
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(DirectoryError::Status(status.as_u16()));
        }
        Ok(response)
    }

    async fn send_with_headers_raw(
        &self,
        method: &str,
        path: &str,
        signed: &SignedHeaders,
        wire: Vec<u8>,
        extra_headers: &[(&'static str, &str)],
    ) -> Result<(reqwest::Response, bool), DirectoryError> {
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
        let response = request.send().await.map_err(request_failure)?;
        let shifted = self.observe_response_date(response.headers());
        Ok((response, shifted))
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
        let response = req.send().await.map_err(request_failure)?;
        let _ = self.observe_response_date(response.headers());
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
        let response = req.send().await.map_err(request_failure)?;
        let _ = self.observe_response_date(response.headers());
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
        let response = req.send().await.map_err(request_failure)?;
        let _ = self.observe_response_date(response.headers());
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
            let code = if registration_code.trim().is_empty() {
                self.registration_code.trim()
            } else {
                registration_code.trim()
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
            if reply.expires_unix_ms >= CHALLENGE_TTL_MS {
                let _ =
                    self.observe_server_unix_ms(reply.expires_unix_ms - CHALLENGE_TTL_MS, false);
            }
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
                self.calibrated_unix_ms(),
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
            let code = if registration_code.trim().is_empty() {
                self.registration_code.trim()
            } else {
                registration_code.trim()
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

    fn create_share(
        &self,
        secret: &SecretKey,
        req: &CreateShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CreateShareReply, DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/share");
            let body = serde_json::to_vec(&req).map_err(|e| DirectoryError::Http(e.to_string()))?;
            let response = self.send_signed(&secret, "POST", &path, body).await?;
            response
                .json::<CreateShareReply>()
                .await
                .map_err(|e| DirectoryError::Decode(e.to_string()))
        })
    }

    fn revoke_share(
        &self,
        secret: &SecretKey,
        req: &RevokeShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        let secret = secret.clone();
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/share/revoke");
            let body = serde_json::to_vec(&req).map_err(|e| DirectoryError::Http(e.to_string()))?;
            self.send_signed(&secret, "POST", &path, body).await?;
            Ok(())
        })
    }

    fn gnb_account(
        &self,
        token: &str,
        req: &GnbAccountRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GnbMeshLease, DirectoryError>> + Send + '_>> {
        let token = token.trim().to_string();
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/gnb/account");
            let bearer = format!("Bearer {token}");
            self.post_json_headers(
                &path,
                &req,
                &[(ACCOUNT_TOKEN_HEADER, &token), ("Authorization", &bearer)],
            )
            .await
        })
    }

    fn gnb_room(
        &self,
        req: &GnbRoomRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GnbMeshLease, DirectoryError>> + Send + '_>> {
        let req = req.clone();
        Box::pin(async move {
            let path = format!("{API_PREFIX}/gnb/room");
            self.post_json_headers(&path, &req, &[]).await
        })
    }
}

/// Parses an RFC 7231 IMF-fixdate string (e.g. `"Fri, 25 Dec 2026 19:25:32 GMT"`)
/// into Unix epoch milliseconds.
fn parse_imf_fixdate_ms(raw: &str) -> Option<u64> {
    let (_, rest) = raw.trim().split_once(',')?;
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let mon_str = parts.next()?;
    let year: i64 = parts.next()?.parse().ok()?;
    let hms = parts.next()?;
    let tz = parts.next()?;
    if tz != "GMT" && tz != "UTC" {
        return None;
    }
    let month: u32 = match mon_str {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    if !(1..=31).contains(&day) || year < 1970 {
        return None;
    }
    let mut t = hms.split(':');
    let hh: u64 = t.next()?.parse().ok()?;
    let mm: u64 = t.next()?.parse().ok()?;
    let ss: u64 = t.next()?.parse().ok()?;
    if t.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = u64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hh * 3600 + mm * 60 + ss.min(59))?;
    secs.checked_mul(1000)?.checked_add(500)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::proto::{NonceCache, SignedHeaders, verify_headers};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn format_http_date(unix_secs: u64) -> String {
        // Civil-from-days (Howard Hinnant algorithm) -> RFC 7231 IMF-fixdate.
        let days = (unix_secs / 86_400) as i64;
        let sod = unix_secs % 86_400;
        let hh = sod / 3600;
        let mm = (sod % 3600) / 60;
        let ss = sod % 60;
        let wday = ((days + 4).rem_euclid(7)) as usize;
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = if m <= 2 { y + 1 } else { y };
        const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
            WDAYS[wday],
            d,
            MONTHS[(m - 1) as usize],
            year,
            hh,
            mm,
            ss
        )
    }

    async fn spawn_skewed_directory_server(skew_ms: i64) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let nonces = Arc::new(NonceCache::new(Duration::from_secs(60)));
        let challenge_bytes = Arc::new(Mutex::new(vec![0x42u8; 32]));

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let nonces = Arc::clone(&nonces);
                let challenge_bytes = Arc::clone(&challenge_bytes);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos;
                        }
                    };
                    let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let mut lines = head_str.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let mut headers = std::collections::HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let content_len: usize = headers
                        .get("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < header_end + 4 + content_len {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = &buf[header_end + 4..header_end + 4 + content_len];

                    let local_ms = HttpDirectory::unix_ms() as i64;
                    let server_now_ms = (local_ms + skew_ms) as u64;
                    let date_hdr = format_http_date(server_now_ms / 1000);

                    let (status, resp_body) = if path == "/api/v1/devices/challenge" {
                        let ch = challenge_bytes.lock().unwrap().clone();
                        let reply = ChallengeReply {
                            challenge_b64: STANDARD.encode(&ch),
                            expires_unix_ms: server_now_ms + 120_000,
                        };
                        ("200 OK", serde_json::to_string(&reply).unwrap())
                    } else {
                        let signed = SignedHeaders {
                            id: headers.get("x-yq-id").cloned().unwrap_or_default(),
                            ts_unix_ms: headers
                                .get("x-yq-ts")
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0),
                            nonce_b64: headers.get("x-yq-nonce").cloned().unwrap_or_default(),
                            signature_b64: headers.get("x-yq-sig").cloned().unwrap_or_default(),
                        };
                        let pk: iroh::PublicKey = signed.id.parse().unwrap();
                        let signed_payload: Vec<u8> =
                            if path == "/api/v1/devices" && method == "POST" {
                                challenge_bytes.lock().unwrap().clone()
                            } else {
                                body.to_vec()
                            };
                        if verify_headers(
                            &pk,
                            &signed,
                            method,
                            path,
                            &signed_payload,
                            server_now_ms,
                            &nonces,
                        )
                        .is_err()
                        {
                            ("401 Unauthorized", "{}".to_owned())
                        } else if path == "/api/v1/devices" {
                            (
                                "200 OK",
                                serde_json::to_string(&RegisterReply {
                                    short_id: "730534867".to_owned(),
                                })
                                .unwrap(),
                            )
                        } else if path == "/api/v1/account/devices/bind" {
                            (
                                "200 OK",
                                serde_json::to_string(&DeviceRow {
                                    short_id: "730534867".to_owned(),
                                    name: "YQ-AMD".to_owned(),
                                    online: true,
                                    platform: "windows".to_owned(),
                                    public_key: pk.to_string(),
                                    alias: String::new(),
                                    hostname: "YQ-AMD".to_owned(),
                                    wol_mac: String::new(),
                                    wol_broadcast: String::new(),
                                    last_seen_unix_ms: Some(server_now_ms),
                                    account_bound: true,
                                })
                                .unwrap(),
                            )
                        } else {
                            ("204 No Content", String::new())
                        }
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nDate: {date_hdr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn register_publish_and_bind_succeed_when_client_clock_is_skewed_by_ten_minutes() {
        let base_url = spawn_skewed_directory_server(600_000).await;
        let secret = SecretKey::from_bytes(&[7u8; 32]);

        // Case 1: Fresh `HttpDirectory` doing `account_bind_device` BEFORE `register`
        // calibrates from the server's HTTP `Date` header and retries once cleanly.
        let bind_dir = HttpDirectory::new(&base_url, "reg-code")
            .unwrap()
            .with_account_token("acct-token");
        let bound = bind_dir
            .account_bind_device(
                &secret,
                "acct-token",
                &AccountBindDeviceRequest {
                    alias: None,
                    wol_mac: None,
                    wol_broadcast: None,
                },
            )
            .await
            .expect("bind should auto-calibrate clock skew via HTTP Date header");
        assert_eq!(bound.short_id, "730534867");

        // Case 2: Fresh `HttpDirectory` doing `register` + `publish` calibrates
        // immediately from `ChallengeReply.expires_unix_ms` on the first try.
        let dir = HttpDirectory::new(&base_url, "reg-code")
            .unwrap()
            .with_account_token("acct-token");
        let short_id = dir
            .register(&secret, "YQ-AMD", "windows", "reg-code")
            .await
            .expect("register should calibrate from challenge expires_unix_ms");
        assert_eq!(short_id, "730534867");

        let addr = EndpointAddr::new(secret.public());
        dir.publish(&secret, &addr)
            .await
            .expect("subsequent publish should reuse calibrated clock offset");

        // Case 3: Negative skew (client clock 10 minutes ahead of server) also calibrates cleanly.
        let behind_url = spawn_skewed_directory_server(-600_000).await;
        let behind_dir = HttpDirectory::new(&behind_url, "  reg-code  ").unwrap();
        let behind_id = behind_dir
            .register(&secret, "YQ-AMD", "windows", "  reg-code  ")
            .await
            .expect("negative clock skew and padded reg-code should succeed");
        assert_eq!(behind_id, "730534867");
    }
}
