//! The password of the mail server, and the address and secret of the webhook.
//! They are nowhere else: not in `config.toml`, the registry, a log or an answer.

use super::settings::{Email, Security};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The store said no. Why is in the log, never what.
#[derive(Debug)]
pub struct StoreError;

/// One entry for each name, which is `email` or `webhook`.
pub trait SecretStore: Send + Sync {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn write(&self, name: &str, value: &[u8]) -> Result<(), StoreError>;
    /// Nothing there is no error.
    fn delete(&self, name: &str) -> Result<(), StoreError>;
}

/// What one entry can hold.
const MAX_BYTES: usize = 2560;

/// The password, and the only server it is for. If `config.toml` names another
/// one, whoever changed it, there is no password.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Login {
    host: String,
    port: u16,
    security: Security,
    pub user: String,
    pub password: String,
}

impl Login {
    pub fn new(email: &Email, password: String) -> Self {
        Self { host: email.host.clone(), port: email.port, security: email.security, user: email.user.clone(), password }
    }

    pub fn is_for(&self, email: &Email) -> bool {
        (&self.host, self.port, self.security, &self.user) == (&email.host, email.port, email.security, &email.user)
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        wipe(std::mem::take(&mut self.password).into_bytes());
    }
}

/// The address is often all somebody needs to write there.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Hook {
    pub url: String,
    pub secret: String,
}

impl Hook {
    pub fn host(&self) -> Option<String> {
        reqwest::Url::parse(&self.url).ok()?.host_str().map(str::to_string)
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        wipe(std::mem::take(&mut self.url).into_bytes());
        wipe(std::mem::take(&mut self.secret).into_bytes());
    }
}

fn wipe(mut bytes: Vec<u8>) {
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

#[derive(Clone)]
pub struct Secrets(pub Arc<dyn SecretStore>);

impl Secrets {
    pub fn login(&self) -> Result<Option<Login>, StoreError> {
        self.get("email")
    }

    pub fn hook(&self) -> Result<Option<Hook>, StoreError> {
        self.get("webhook")
    }

    pub fn put_login(&self, login: Option<&Login>) -> Result<(), StoreError> {
        self.put("email", login)
    }

    pub fn put_hook(&self, hook: Option<&Hook>) -> Result<(), StoreError> {
        self.put("webhook", hook)
    }

    /// Both of them, also if one cannot be deleted.
    pub fn forget(&self) -> Result<(), StoreError> {
        let login = self.put_login(None);
        self.put_hook(None).and(login)
    }

    pub fn fits(value: &impl Serialize) -> bool {
        serde_json::to_vec(value).is_ok_and(|v| {
            let fits = v.len() <= MAX_BYTES;
            wipe(v);
            fits
        })
    }

    fn get<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, StoreError> {
        let Some(bytes) = self.0.read(name)? else { return Ok(None) };
        let value = serde_json::from_slice(&bytes).ok();
        wipe(bytes);
        if value.is_none() {
            tracing::warn!("The stored {} secret cannot be read, so it counts as not set", name);
        }
        Ok(value)
    }

    fn put(&self, name: &str, value: Option<&impl Serialize>) -> Result<(), StoreError> {
        let Some(value) = value else { return self.0.delete(name) };
        let bytes = serde_json::to_vec(value).map_err(|_| StoreError)?;
        let done = self.0.write(name, &bytes);
        wipe(bytes);
        done
    }
}

/// The Credential Manager of the account this service runs as.
pub struct CredentialManager {
    #[cfg(windows)]
    prefix: String,
}

#[cfg(windows)]
impl CredentialManager {
    /// Each data folder has entries of its own.
    pub fn new(data_dir: &std::path::Path) -> Self {
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(data_dir.to_string_lossy().to_lowercase());
        let hash: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
        Self { prefix: format!("PlayoutTranscode/{hash}") }
    }

    fn target(&self, name: &str) -> Vec<u16> {
        format!("{}/{name}", self.prefix).encode_utf16().chain([0]).collect()
    }

    fn failed(what: &str) -> StoreError {
        tracing::error!("Credential Manager, {}: {}", what, std::io::Error::last_os_error());
        StoreError
    }

    fn nothing_there() -> bool {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
        // SAFETY: reads the error of the call just before, on this thread.
        unsafe { GetLastError() == ERROR_NOT_FOUND }
    }
}

#[cfg(windows)]
impl SecretStore for CredentialManager {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC};
        let target = self.target(name);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name, and the answer is freed below.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            return if Self::nothing_there() { Ok(None) } else { Err(Self::failed("read")) };
        }
        // SAFETY: the call succeeded, so `found` is a credential whose blob has
        // the size it says. It is ours until `CredFree`.
        unsafe {
            let (blob, size) = ((*found).CredentialBlob, (*found).CredentialBlobSize as usize);
            let value = if blob.is_null() { Vec::new() } else {
                let blob = std::slice::from_raw_parts_mut(blob, size);
                let value = blob.to_vec();
                blob.fill(0);
                std::hint::black_box(&blob);
                value
            };
            CredFree(found.cast());
            Ok(Some(value))
        }
    }

    fn write(&self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        use windows_sys::Win32::Security::Credentials::{
            CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        };
        let mut target = self.target(name);
        let mut value = value.to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: value.len() as u32,
            CredentialBlob: value.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: both buffers live through the call, and the size is the real one.
        let ok = unsafe { CredWriteW(&credential, 0) };
        // Before the buffers go: it asks for the error of the call just before.
        let done = if ok == 0 { Err(Self::failed("write")) } else { Ok(()) };
        wipe(value);
        done
    }

    fn delete(&self, name: &str) -> Result<(), StoreError> {
        use windows_sys::Win32::Security::Credentials::{CredDeleteW, CRED_TYPE_GENERIC};
        let target = self.target(name);
        // SAFETY: a NUL-terminated name.
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok != 0 || Self::nothing_there() { Ok(()) } else { Err(Self::failed("delete")) }
    }
}

/// Only Windows has one. Without it nothing secret can be kept.
#[cfg(not(windows))]
impl CredentialManager {
    pub fn new(_data_dir: &std::path::Path) -> Self {
        Self {}
    }
}

#[cfg(not(windows))]
impl SecretStore for CredentialManager {
    fn read(&self, _name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(None)
    }

    fn write(&self, _name: &str, _value: &[u8]) -> Result<(), StoreError> {
        Err(StoreError)
    }

    fn delete(&self, _name: &str) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn both_are_forgotten_also_if_one_is_not_there_or_stays() {
        struct Names(std::sync::Mutex<Vec<String>>, &'static str);
        impl SecretStore for Names {
            fn read(&self, _: &str) -> Result<Option<Vec<u8>>, StoreError> { unreachable!() }
            fn write(&self, _: &str, _: &[u8]) -> Result<(), StoreError> { unreachable!() }
            fn delete(&self, name: &str) -> Result<(), StoreError> {
                self.0.lock().unwrap().push(name.into());
                if name == self.1 { Err(StoreError) } else { Ok(()) }
            }
        }
        for (stays, all) in [("", true), ("email", false), ("webhook", false)] {
            let store = Arc::new(Names(Default::default(), stays));
            assert_eq!(Secrets(store.clone()).forget().is_ok(), all, "{stays}");
            assert_eq!(*store.0.lock().unwrap(), ["email", "webhook"], "{stays}");
        }
    }

    /// Writes to the real Credential Manager of this account, under a random
    /// name, and removes it again.
    #[test]
    #[ignore = "writes to the real Credential Manager"]
    fn the_credential_manager_keeps_and_forgets() {
        struct Removed(CredentialManager);
        impl Drop for Removed {
            fn drop(&mut self) {
                let _ = self.0.delete("email");
            }
        }
        let store = Removed(CredentialManager { prefix: format!("PlayoutTranscode/test-{}", uuid::Uuid::new_v4()) });
        let store = &store.0;
        assert!(store.read("email").unwrap().is_none());
        store.delete("email").unwrap();
        for value in ["one".to_string(), "δύο".to_string(), "x".repeat(MAX_BYTES)] {
            store.write("email", value.as_bytes()).unwrap();
            assert_eq!(store.read("email").unwrap().unwrap(), value.as_bytes());
        }
        store.delete("email").unwrap();
        assert!(store.read("email").unwrap().is_none());
    }
}
