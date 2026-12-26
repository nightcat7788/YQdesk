//! Directory client: the trait over the self-hosted directory that maps
//! nine-digit short IDs to addresses, its signed-header protocol
//! ([`proto`]), the reqwest implementation ([`http`]) and an in-memory fake
//! ([`fake`]) for tests.

pub mod fake;
pub mod http;
pub mod proto;

use std::future::Future;
use std::pin::Pin;

use iroh::{EndpointAddr, SecretKey};

pub use crate::gnb::{GnbMeshLease, GnbMeshPeer};
pub use fake::FakeDirectory;
pub use http::HttpDirectory;
pub use proto::{
    ACCOUNT_TOKEN_HEADER, AccountAuthReply, AccountBindDeviceRequest, AccountDeviceMetaRequest,
    AccountLoginRequest, AccountRegisterRequest, ChallengeReply, ChallengeRequest,
    CreateShareReply, CreateShareRequest, DeviceRow, DevicesReply, GnbAccountRequest,
    GnbRoomRequest, LookupReply, NonceCache, PublishRequest, REGISTRATION_CODE_HEADER,
    RegisterReply, RegisterRequest, RelayReply, RevokeShareRequest, SignedHeaders, VerifyError,
    sign_headers, signature_input, verify_headers,
};

/// Every route sits under this prefix on the server.
pub const API_PREFIX: &str = "/api/v1";

/// First bytes of every signed payload (see [`proto::signature_input`]).
pub const SIGN_DOMAIN: &[u8] = b"yq-directory1";

#[derive(Debug, thiserror::Error)]
pub enum DirectoryError {
    #[error("config: {0}")]
    Config(String),
    #[error("http: {0}")]
    Http(String),
    #[error("server returned {0}")]
    Status(u16),
    #[error("decode: {0}")]
    Decode(String),
}

/// The directory client. Async on purpose (S2): the only real implementation
/// is reqwest (async), and its callers live on tokio workers (`run_presence`,
/// the connect dispatch) — a synchronous method could not run correctly on
/// either end. The methods return boxed futures so `Arc<dyn Directory>` stays
/// object safe (native async fn in trait does not give an object-safe trait on
/// Rust 1.x); the fake wraps its synchronous logic in
/// `Box::pin(std::future::ready(..))`.
pub trait Directory: Send + Sync {
    /// Challenge registration (idempotent: the same key gets its short ID
    /// back). `registration_code` rides the challenge request; a wrong code
    /// and an unknown public key are the same `Status(401)` — the client does
    /// not distinguish them and shows one message (ruling R-2A-4).
    fn register(
        &self,
        secret: &SecretKey,
        name: &str,
        platform: &str,
        registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<String, DirectoryError>> + Send + '_>>;

    /// Publishes the address and refreshes the online state (the heartbeat is
    /// this same call every 30 s).
    fn publish(
        &self,
        secret: &SecretKey,
        addr: &EndpointAddr,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>>;

    fn lookup(
        &self,
        secret: &SecretKey,
        short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<LookupReply, DirectoryError>> + Send + '_>>;

    fn devices(
        &self,
        secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>>;

    fn relay(
        &self,
        secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>>;

    fn account_register(
        &self,
        _username: &str,
        _password: &str,
        _registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_login(
        &self,
        _username: &str,
        _password: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_logout(
        &self,
        _token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_devices(
        &self,
        _token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_bind_device(
        &self,
        _secret: &SecretKey,
        _token: &str,
        _req: &AccountBindDeviceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_unbind_device(
        &self,
        _token: &str,
        _short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn account_update_device_meta(
        &self,
        _token: &str,
        _short_id: &str,
        _req: &AccountDeviceMetaRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn create_share(
        &self,
        _secret: &SecretKey,
        _req: &CreateShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CreateShareReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn revoke_share(
        &self,
        _secret: &SecretKey,
        _req: &RevokeShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn gnb_account(
        &self,
        _token: &str,
        _req: &GnbAccountRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GnbMeshLease, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }

    fn gnb_room(
        &self,
        _req: &GnbRoomRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GnbMeshLease, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(Err(DirectoryError::Status(501))))
    }
}
