//! The certificate of this service: made once, and the same for as long as its
//! folder lives, because whoever paired with it knows it by its fingerprint.

use super::{Failure, Trouble};
use crate::db;
use rcgen::{date_time_ymd, CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `registry_meta` key of the fingerprint, which is no secret. It tells a file
/// that was lost or exchanged from one that was never made.
const META: &str = "tls_fingerprint";
/// Of the one that is being made. If the service stops before it is done, the
/// file is known by this.
const NEXT: &str = "tls_next_fingerprint";

pub struct Identity {
    pub config: Arc<ServerConfig>,
    /// SHA-256 of the certificate, in hex.
    pub fingerprint: String,
}

fn file_in(data: &Path) -> PathBuf {
    data.join("tls").join("identity.pem")
}

pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
}

/// The one there is, or a first one. Never silently another one.
pub async fn open(pool: &SqlitePool, data: &Path) -> Result<Identity, Failure> {
    let known = known(pool).await.map_err(unreadable)?;
    let path = file_in(data);
    let read = off_runtime(move || match std::fs::read(path) {
        Ok(pem) => Ok(Some(pem)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    });
    let pem = match read.await {
        Ok(Some(pem)) => pem,
        Ok(None) if known.is_some() => return Err(Trouble::CertificateMissing.into()),
        Ok(None) => return make(pool, data).await,
        Err(e) => return Err(unreadable(e)),
    };
    let identity = parse(&pem).ok_or(Trouble::CertificateUnreadable)?;
    if known.as_ref() == Some(&identity.fingerprint) {
        return Ok(identity);
    }
    let next = db::meta_get(pool, NEXT).await.map_err(unreadable)?;
    if next.as_ref() != Some(&identity.fingerprint) {
        // Not made here, so somebody else may have its private key.
        return Err(Trouble::CertificateChanged.into());
    }
    db::meta_set(pool, META, &identity.fingerprint).await.map_err(unreadable)?;
    Ok(identity)
}

/// A new one in the place of whatever is there.
pub async fn make(pool: &SqlitePool, data: &Path) -> Result<Identity, Failure> {
    let pem = generate().map_err(unreadable)?;
    let identity = parse(pem.as_bytes()).ok_or(Trouble::CertificateUnreadable)?;
    // Before the file, so that a stop between any two steps leaves the old one or
    // the new one, and both are known.
    db::meta_set(pool, NEXT, &identity.fingerprint).await.map_err(unreadable)?;
    let path = file_in(data);
    off_runtime(move || {
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        crate::config_file::write_secret(&path, pem.as_bytes())
    })
    .await
    .map_err(unreadable)?;
    db::meta_set(pool, META, &identity.fingerprint).await.map_err(unreadable)?;
    tracing::info!("made a certificate for the encrypted port, fingerprint {}", identity.fingerprint);
    Ok(identity)
}

fn unreadable(why: impl std::fmt::Display) -> Failure {
    Failure::new(Trouble::CertificateUnreadable, why)
}

async fn off_runtime<T: Send + 'static>(call: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(call).await.unwrap_or_else(|e| Err(io::Error::other(e)))
}

/// Without the address or the name of this computer: they change, and then the
/// certificate would have to. Nor does a wrong clock make it invalid.
fn generate() -> Result<String, rcgen::Error> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut params = CertificateParams::new(vec!["localhost".to_string()])?;
    params.distinguished_name.push(DnType::CommonName, "PlayoutTranscode");
    params.not_before = date_time_ymd(2020, 1, 1);
    params.not_after = date_time_ymd(2099, 12, 31);
    let certificate = params.self_signed(&key)?;
    Ok(certificate.pem() + &key.serialize_pem())
}

fn parse(pem: &[u8]) -> Option<Identity> {
    let certificate = CertificateDer::from_pem_slice(pem).ok()?;
    let key = PrivateKeyDer::from_pem_slice(pem).ok()?;
    let fingerprint = fingerprint(&certificate);
    // Marked so because it has nothing against the quantum computers of later.
    // The library that has takes five times as long to build, and what crosses
    // a studio network today is worth nothing by then.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .ok()?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(Identity { config: Arc::new(config), fingerprint })
}

/// The fingerprint, also while the port is closed.
pub async fn known(pool: &SqlitePool) -> Result<Option<String>, sqlx::Error> {
    db::meta_get(pool, META).await
}
