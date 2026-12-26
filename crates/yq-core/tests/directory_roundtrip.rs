//! Contract tests for the `Directory` trait over `FakeDirectory`, plus the
//! register request's signed-header round trip (ruling R-2A-10).
//!
//! No network: everything runs against the in-memory fake and the in-process
//! sign/verify pair. HTTP-specific behaviour (status codes, header names on
//! the wire) is Task 7's server tests.

use std::time::Duration;

use iroh::{EndpointAddr, SecretKey, TransportAddr};
use yq_core::directory::{
    API_PREFIX, Directory, DirectoryError, FakeDirectory, NonceCache, VerifyError, sign_headers,
    verify_headers,
};

/// A plausible published address for the device behind `secret`.
fn sample_addr(secret: &SecretKey) -> EndpointAddr {
    EndpointAddr::from_parts(
        secret.public(),
        [TransportAddr::Ip("127.0.0.1:8720".parse().unwrap())],
    )
}

/// Registers one device and returns its short ID.
async fn registered_short_id(dir: &FakeDirectory, secret: &SecretKey) -> String {
    dir.register(secret, "desk", "windows", "registration-code")
        .await
        .unwrap()
}

#[tokio::test]
async fn register_is_idempotent_per_key() {
    let dir = FakeDirectory::new();
    let secret = SecretKey::generate();
    let first = registered_short_id(&dir, &secret).await;
    let second = registered_short_id(&dir, &secret).await;
    assert_eq!(first, second, "the same key must keep its short ID");
    assert_eq!(first.len(), 9, "the short ID must be nine digits");
    assert!(
        first.bytes().all(|b| b.is_ascii_digit()),
        "the short ID `{first}` must be digits only"
    );
}

#[tokio::test]
async fn publish_then_lookup_returns_the_address_and_online() {
    let dir = FakeDirectory::new();
    let secret = SecretKey::generate();
    let short_id = registered_short_id(&dir, &secret).await;
    let addr = sample_addr(&secret);
    dir.publish(&secret, &addr).await.unwrap();
    let reply = dir.lookup(&secret, &short_id).await.unwrap();
    assert_eq!(reply.public_key, secret.public().to_string());
    assert_eq!(reply.short_id, short_id);
    assert_eq!(reply.name, "desk");
    assert!(reply.online);
    assert_eq!(reply.endpoint_addr.as_ref(), Some(&addr));
    assert!(reply.last_seen_unix_ms.is_some());
}

#[tokio::test]
async fn lookup_of_an_unknown_short_id_is_an_error() {
    let dir = FakeDirectory::new();
    let secret = SecretKey::generate();
    registered_short_id(&dir, &secret).await;
    let err = dir.lookup(&secret, "987654321").await.unwrap_err();
    assert!(
        matches!(err, DirectoryError::Status(404)),
        "an unknown short ID must read as a 404, got {err:?}"
    );
}

#[tokio::test]
async fn stale_presence_reads_offline() {
    let dir = FakeDirectory::new();
    let secret = SecretKey::generate();
    let short_id = registered_short_id(&dir, &secret).await;
    dir.publish(&secret, &sample_addr(&secret)).await.unwrap();
    dir.set_offline(&secret);
    let reply = dir.lookup(&secret, &short_id).await.unwrap();
    assert!(!reply.online);
    assert_eq!(reply.endpoint_addr, None);
}

#[tokio::test]
async fn relay_url_round_trips() {
    let dir = FakeDirectory::new().with_relay("https://127.0.0.1:8711");
    let secret = SecretKey::generate();
    assert_eq!(
        dir.relay(&secret).await.unwrap(),
        Some("https://127.0.0.1:8711".to_string())
    );
    // Without a configured relay the reply is `None` (as before Task 8).
    assert_eq!(FakeDirectory::new().relay(&secret).await.unwrap(), None);
}

/// Ruling R-2A-10: the register POST's signed headers are the usual four,
/// signing the challenge bytes — the server verifies them through the same
/// `verify_headers` as every other call. Pinned without a server: the exact
/// bytes the client signs verify, and a different challenge (or tampered
/// bytes) fails the signature.
#[test]
fn register_signed_headers_verify_over_the_challenge_bytes() {
    let secret = SecretKey::generate();
    let public = secret.public();
    let path = format!("{API_PREFIX}/devices");
    // As decoded from the challenge reply's `challenge_b64`.
    let challenge = b"32 random challenge bytes go here";
    let now_unix_ms = 1_000;
    let nonce = [7u8; 16];
    let headers = sign_headers(&secret, "POST", &path, challenge, now_unix_ms, &nonce);

    // The same challenge bytes verify (fresh nonce cache: first use).
    let nonces = NonceCache::new(Duration::from_secs(60));
    verify_headers(
        &public,
        &headers,
        "POST",
        &path,
        challenge,
        now_unix_ms,
        &nonces,
    )
    .unwrap();

    // A different challenge fails the signature (fresh cache again, so the
    // failure is `Signature`, not `NonceReplay`).
    let other = b"a different challenge";
    let nonces = NonceCache::new(Duration::from_secs(60));
    assert!(matches!(
        verify_headers(
            &public,
            &headers,
            "POST",
            &path,
            other,
            now_unix_ms,
            &nonces
        ),
        Err(VerifyError::Signature(_))
    ));
}

#[tokio::test]
async fn create_and_revoke_share_round_trips_and_redacts_temp_code() {
    use yq_core::directory::{CreateShareRequest, RevokeShareRequest};

    let dir = FakeDirectory::new();
    let owner = SecretKey::generate();
    let stranger = SecretKey::generate();

    let req = CreateShareRequest {
        ttl_secs: 900,
        temp_code: "SECRET88".into(),
        device_name: "Demo-PC".into(),
    };
    let dbg_str = format!("{req:?}");
    assert!(
        !dbg_str.contains("SECRET88"),
        "CreateShareRequest Debug must redact temp_code: {dbg_str}"
    );

    // Unregistered device -> 401.
    assert!(matches!(
        dir.create_share(&owner, &req).await,
        Err(DirectoryError::Status(401))
    ));

    registered_short_id(&dir, &owner).await;
    registered_short_id(&dir, &stranger).await;

    let reply = dir.create_share(&owner, &req).await.unwrap();
    assert!(!reply.share_id.is_empty());
    assert!(!reply.share_token.is_empty());
    assert_eq!(reply.share_path, format!("/s/{}", reply.share_token));

    // Stranger cannot revoke owner's share -> 404.
    assert!(matches!(
        dir.revoke_share(
            &stranger,
            &RevokeShareRequest {
                share_id: reply.share_id.clone(),
            },
        )
        .await,
        Err(DirectoryError::Status(404))
    ));

    // Owner revokes successfully; second revoke -> 404.
    dir.revoke_share(
        &owner,
        &RevokeShareRequest {
            share_id: reply.share_id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        dir.revoke_share(
            &owner,
            &RevokeShareRequest {
                share_id: reply.share_id,
            },
        )
        .await,
        Err(DirectoryError::Status(404))
    ));
}
