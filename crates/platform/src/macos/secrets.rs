// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Remembered remote credentials in macOS Keychain Services.
//!
//! Stores one generic password item (`kSecClassGenericPassword`) per normalized remote identity:
//! - `kSecAttrService`: [`SERVICE`] (`com.arkex.app.remote`)
//! - `kSecAttrAccount` and `kSecAttrLabel`: [`arke_remote::creds::target_name`]
//!   (`ArkeX:<scheme>://<user>@<host>:<port>`)
//! - `kSecValueData`: UTF-8 bytes of the server password or SSH private-key passphrase
//!
//! Targets macOS 13.0+ standard login Keychain Services without `kSecUseDataProtectionKeychain`,
//! so ad hoc development/release bundles and Apple-signed bundles both work without restricted
//! entitlements. Ad hoc rebuilds change the binary cdhash and can prompt macOS Keychain ACL
//! consent again; signing with a stable Apple identity preserves ACL continuity across rebuilds.
//!
//! Never enumerates, reads, or deletes unrelated Keychain items, never alters default or search-
//! list keychains, never weakens item ACLs, and never runs on the UI thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, OnceLock};

use arke_core::remote::RemoteUrl;
use arke_remote::creds::{SecretError, SecretStore, target_name};
use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate, SecKeychainItem,
    errSecItemNotFound, errSecSuccess, kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecClass,
    kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne, kSecReturnData, kSecReturnRef,
    kSecValueData,
};
use parking_lot::Mutex;

#[cfg(test)]
use objc2_core_foundation::CFArray;
#[cfg(test)]
use objc2_security::{SecKeychain, kSecMatchSearchList, kSecUseKeychain};

/// Service name isolating ArkeX remote credentials from other Keychain entries.
pub const SERVICE: &str = "com.arkex.app.remote";

/// macOS Keychain Services credential store. Every operation may block or wait on a system prompt
/// and must run on a background thread.
pub struct Keychain;

fn global_store() -> &'static KeychainStore<SystemKeychain> {
    static STORE: OnceLock<KeychainStore<SystemKeychain>> = OnceLock::new();
    STORE.get_or_init(|| KeychainStore::new(SERVICE, SystemKeychain))
}

impl SecretStore for Keychain {
    fn load(&self, url: &RemoteUrl) -> Option<String> {
        match self.load_secret(url) {
            Ok(secret) => secret,
            Err(err) => {
                log::info!(
                    "keychain did not read credentials for {}: {err:?}",
                    url.host
                );
                None
            }
        }
    }

    fn save(&self, url: &RemoteUrl, secret: &str) {
        if let Err(err) = self.save_secret(url, secret) {
            log::warn!(
                "keychain did not save credentials for {}: {err:?}",
                url.host
            );
        }
    }

    fn forget(&self, url: &RemoteUrl) {
        if let Err(err) = self.forget_secret(url) {
            log::warn!(
                "keychain did not delete credentials for {}: {err:?}",
                url.host
            );
        }
    }

    fn load_secret(&self, url: &RemoteUrl) -> Result<Option<String>, SecretError> {
        global_store().load_secret(url)
    }

    fn save_secret(&self, url: &RemoteUrl, secret: &str) -> Result<(), SecretError> {
        global_store().save_secret(url, secret)
    }

    fn forget_secret(&self, url: &RemoteUrl) -> Result<(), SecretError> {
        global_store().forget_secret(url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddFailure {
    Duplicate,
    Error(SecretError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateFailure {
    NotFound,
    Error(SecretError),
}

trait KeychainBackend: Send + Sync + 'static {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, SecretError>;
    fn add(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), AddFailure>;
    fn update(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), UpdateFailure>;
    fn delete(&self, service: &str, account: &str) -> Result<(), SecretError>;
}

/// Valid non-null sentinel address for zero-length secret updates so macOS Keychain replaces
/// the item's payload with 0 bytes instead of treating `NULL` as "leave data unchanged".
static EMPTY_SECRET_BYTE: u8 = 0;

#[derive(Default)]
struct AccountState {
    /// Incremented before and after every explicit save/forget so stale in-flight reads cannot
    /// reinstate suppression after a newer explicit operation.
    generation: u64,
    suppressed: Option<SecretError>,
}

#[derive(Default)]
struct AccountSlot {
    /// Serializes automatic lookups for one account so concurrent reads do not open multiple
    /// OS Keychain prompts before the first denial/lock is recorded.
    read_gate: Mutex<()>,
    /// Serializes explicit save/forget mutations for one account without blocking on a stalled
    /// automatic read.
    write_gate: Mutex<()>,
    /// Per-account generation and suppression state; never held across backend I/O.
    state: Mutex<AccountState>,
}

struct KeychainStore<B> {
    service: String,
    backend: B,
    /// Per-account coordination slots; outer map lock is never held across backend I/O.
    accounts: Mutex<HashMap<String, Arc<AccountSlot>>>,
}

impl<B: KeychainBackend> KeychainStore<B> {
    fn new(service: impl Into<String>, backend: B) -> Self {
        Self {
            service: service.into(),
            backend,
            accounts: Mutex::new(HashMap::new()),
        }
    }

    fn slot(&self, account: &str) -> Arc<AccountSlot> {
        let mut accounts = self.accounts.lock();
        Arc::clone(
            accounts
                .entry(account.to_owned())
                .or_insert_with(|| Arc::new(AccountSlot::default())),
        )
    }

    fn load_secret(&self, url: &RemoteUrl) -> Result<Option<String>, SecretError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "macOS Keychain load must not run on the UI thread"
        );
        if url.user.is_none() {
            return Ok(None);
        }
        let account = target_name(url);
        let slot = self.slot(&account);
        let _read_guard = slot.read_gate.lock();
        let start_gen = {
            let state = slot.state.lock();
            if let Some(err) = state.suppressed {
                return Err(err);
            }
            state.generation
        };
        match self.backend.read(&self.service, &account) {
            Ok(Some(bytes)) => match String::from_utf8(bytes) {
                Ok(secret) => Ok(Some(secret)),
                Err(err) => {
                    let mut raw = err.into_bytes();
                    raw.fill(0);
                    Err(SecretError::Malformed)
                }
            },
            Ok(None) => Ok(None),
            Err(err @ (SecretError::Denied | SecretError::Locked)) => {
                let mut state = slot.state.lock();
                if state.generation == start_gen {
                    state.suppressed = Some(err);
                }
                drop(state);
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    fn save_secret(&self, url: &RemoteUrl, secret: &str) -> Result<(), SecretError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "macOS Keychain save must not run on the UI thread"
        );
        if url.user.is_none() {
            return Err(SecretError::Failed);
        }
        let account = target_name(url);
        let slot = self.slot(&account);
        let _write_guard = slot.write_gate.lock();
        {
            let mut state = slot.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.suppressed = None;
        }
        let bytes = secret.as_bytes();
        let result = match self.backend.add(&self.service, &account, &account, bytes) {
            Ok(()) => Ok(()),
            Err(AddFailure::Error(err)) => Err(err),
            Err(AddFailure::Duplicate) => {
                match self
                    .backend
                    .update(&self.service, &account, &account, bytes)
                {
                    Ok(()) => Ok(()),
                    Err(UpdateFailure::Error(err)) => Err(err),
                    // Concurrent delete between add and update: retry add once.
                    Err(UpdateFailure::NotFound) => self
                        .backend
                        .add(&self.service, &account, &account, bytes)
                        .map_err(|failure| match failure {
                            AddFailure::Duplicate => SecretError::Failed,
                            AddFailure::Error(err) => err,
                        }),
                }
            }
        };
        {
            let mut state = slot.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.suppressed = None;
        }
        result
    }

    fn forget_secret(&self, url: &RemoteUrl) -> Result<(), SecretError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "macOS Keychain forget must not run on the UI thread"
        );
        if url.user.is_none() {
            return Ok(());
        }
        let account = target_name(url);
        let slot = self.slot(&account);
        let _write_guard = slot.write_gate.lock();
        {
            let mut state = slot.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.suppressed = None;
        }
        let result = self.backend.delete(&self.service, &account);
        {
            let mut state = slot.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.suppressed = None;
        }
        result
    }
}

impl<B: KeychainBackend> SecretStore for KeychainStore<B> {
    fn load(&self, url: &RemoteUrl) -> Option<String> {
        self.load_secret(url).ok().flatten()
    }

    fn save(&self, url: &RemoteUrl, secret: &str) {
        let _ = self.save_secret(url, secret);
    }

    fn forget(&self, url: &RemoteUrl) {
        let _ = self.forget_secret(url);
    }

    fn load_secret(&self, url: &RemoteUrl) -> Result<Option<String>, SecretError> {
        Self::load_secret(self, url)
    }

    fn save_secret(&self, url: &RemoteUrl, secret: &str) -> Result<(), SecretError> {
        Self::save_secret(self, url, secret)
    }

    fn forget_secret(&self, url: &RemoteUrl) -> Result<(), SecretError> {
        Self::forget_secret(self, url)
    }
}

/// Maps a Security.framework `OSStatus` failure to the domain [`SecretError`].
fn classify_status(status: i32) -> SecretError {
    match status {
        objc2_security::errSecUserCanceled
        | objc2_security::errSecAuthFailed
        | objc2_security::errSecNoAccessForItem => SecretError::Denied,
        objc2_security::errSecInteractionNotAllowed
        | objc2_security::errSecInteractionRequired
        | objc2_security::errSecDataNotAvailable => SecretError::Locked,
        objc2_security::errSecNotAvailable
        | objc2_security::errSecNoSuchKeychain
        | objc2_security::errSecInvalidKeychain
        | objc2_security::errSecNoDefaultKeychain
        | objc2_security::errSecNoStorageModule
        | objc2_security::errSecMissingEntitlement
        | objc2_security::errSecRestrictedAPI
        | objc2_security::errSecServiceNotAvailable => SecretError::Unavailable,
        objc2_security::errSecDecode | objc2_security::errSecInvalidData => SecretError::Malformed,
        _ => SecretError::Failed,
    }
}

struct SystemKeychain;

impl KeychainBackend for SystemKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        sec_read(service, account, None)
    }

    fn add(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), AddFailure> {
        sec_add(service, account, label, secret, None)
    }

    fn update(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), UpdateFailure> {
        sec_update(service, account, label, secret, None)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), SecretError> {
        sec_delete(service, account, None)
    }
}

fn sec_key(sym: unsafe fn() -> &'static CFString) -> &'static CFString {
    // SAFETY: Each passed accessor reads one immutable Security.framework CFString constant.
    unsafe { sym() }
}

unsafe fn key_class() -> &'static CFString {
    // SAFETY: `kSecClass` is an immutable Security.framework constant.
    unsafe { kSecClass }
}
unsafe fn val_generic_password() -> &'static CFString {
    // SAFETY: `kSecClassGenericPassword` is an immutable Security.framework constant.
    unsafe { kSecClassGenericPassword }
}
unsafe fn key_service() -> &'static CFString {
    // SAFETY: `kSecAttrService` is an immutable Security.framework constant.
    unsafe { kSecAttrService }
}
unsafe fn key_account() -> &'static CFString {
    // SAFETY: `kSecAttrAccount` is an immutable Security.framework constant.
    unsafe { kSecAttrAccount }
}
unsafe fn key_label() -> &'static CFString {
    // SAFETY: `kSecAttrLabel` is an immutable Security.framework constant.
    unsafe { kSecAttrLabel }
}
unsafe fn key_value_data() -> &'static CFString {
    // SAFETY: `kSecValueData` is an immutable Security.framework constant.
    unsafe { kSecValueData }
}
unsafe fn key_return_data() -> &'static CFString {
    // SAFETY: `kSecReturnData` is an immutable Security.framework constant.
    unsafe { kSecReturnData }
}
unsafe fn key_return_ref() -> &'static CFString {
    // SAFETY: `kSecReturnRef` is an immutable Security.framework constant.
    unsafe { kSecReturnRef }
}
unsafe fn key_match_limit() -> &'static CFString {
    // SAFETY: `kSecMatchLimit` is an immutable Security.framework constant.
    unsafe { kSecMatchLimit }
}
unsafe fn val_match_limit_one() -> &'static CFString {
    // SAFETY: `kSecMatchLimitOne` is an immutable Security.framework constant.
    unsafe { kSecMatchLimitOne }
}

#[cfg(test)]
unsafe fn key_use_keychain() -> &'static CFString {
    // SAFETY: `kSecUseKeychain` is an immutable Security.framework constant.
    unsafe { kSecUseKeychain }
}

#[cfg(test)]
unsafe fn key_match_search_list() -> &'static CFString {
    // SAFETY: `kSecMatchSearchList` is an immutable Security.framework constant.
    unsafe { kSecMatchSearchList }
}

#[cfg(not(test))]
type ScopeKeychain<'a> = std::marker::PhantomData<&'a ()>;
#[cfg(test)]
type ScopeKeychain<'a> = &'a SecKeychain;

#[cfg(test)]
fn scoped_dict<'a>(
    base_keys: &[&'a CFString],
    base_values: &[&'a CFType],
    extra: Option<(&'a CFString, &'a CFType)>,
) -> CFRetained<CFDictionary<CFString, CFType>> {
    let mut keys = base_keys.to_vec();
    let mut values = base_values.to_vec();
    if let Some((key, value)) = extra {
        keys.push(key);
        values.push(value);
    }
    CFDictionary::<CFString, CFType>::from_slices(&keys, &values)
}

#[cfg(not(test))]
fn scoped_dict<'a>(
    base_keys: &[&'a CFString],
    base_values: &[&'a CFType],
    _extra: Option<(&'a CFString, &'a CFType)>,
) -> CFRetained<CFDictionary<CFString, CFType>> {
    CFDictionary::<CFString, CFType>::from_slices(base_keys, base_values)
}

fn sec_read(
    service: &str,
    account: &str,
    scope: Option<ScopeKeychain<'_>>,
) -> Result<Option<Vec<u8>>, SecretError> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let return_data = CFBoolean::new(true);
    let keys = [
        sec_key(key_class),
        sec_key(key_service),
        sec_key(key_account),
        sec_key(key_return_data),
        sec_key(key_match_limit),
    ];
    let values: [&CFType; 5] = [
        sec_key(val_generic_password).as_ref(),
        service.as_ref(),
        account.as_ref(),
        return_data.as_ref(),
        sec_key(val_match_limit_one).as_ref(),
    ];
    #[cfg(test)]
    let search_list = scope.map(|kc| CFArray::from_objects(&[kc]));
    #[cfg(test)]
    let extra = search_list
        .as_ref()
        .map(|list| (sec_key(key_match_search_list), list.as_ref()));
    #[cfg(not(test))]
    let extra = {
        let _ = scope;
        None
    };

    let query = scoped_dict(&keys, &values, extra);
    let mut raw: *const CFType = std::ptr::null();
    // SAFETY: `query` is a valid CFDictionary with CFString keys and CFType values; `raw` is a
    // valid out-pointer that receives a +1 retained CFType on `errSecSuccess`.
    let status = unsafe { SecItemCopyMatching(query.as_opaque(), &raw mut raw) };
    if status == errSecItemNotFound {
        return Ok(None);
    }
    if status != errSecSuccess {
        return Err(classify_status(status));
    }
    let Some(ptr) = NonNull::new(raw.cast_mut()) else {
        return Err(SecretError::Malformed);
    };
    // SAFETY: `SecItemCopyMatching` returned `errSecSuccess` with a non-null owned CFTypeRef.
    let item = unsafe { CFRetained::from_raw(ptr) };
    let Ok(data) = item.downcast::<CFData>() else {
        return Err(SecretError::Malformed);
    };
    Ok(Some(data.to_vec()))
}

fn sec_add(
    service: &str,
    account: &str,
    label: &str,
    secret: &[u8],
    scope: Option<ScopeKeychain<'_>>,
) -> Result<(), AddFailure> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let label = CFString::from_str(label);
    let data = CFData::from_bytes(secret);
    let keys = [
        sec_key(key_class),
        sec_key(key_service),
        sec_key(key_account),
        sec_key(key_label),
        sec_key(key_value_data),
    ];
    let values: [&CFType; 5] = [
        sec_key(val_generic_password).as_ref(),
        service.as_ref(),
        account.as_ref(),
        label.as_ref(),
        data.as_ref(),
    ];
    #[cfg(test)]
    let extra = scope.map(|kc| (sec_key(key_use_keychain), kc.as_ref()));
    #[cfg(not(test))]
    let extra = {
        let _ = scope;
        None
    };

    let attrs = scoped_dict(&keys, &values, extra);
    // SAFETY: `attrs` is a valid CFDictionary with CFString keys and CFType values; result is null.
    let status = unsafe { SecItemAdd(attrs.as_opaque(), null_mut()) };
    match status {
        objc2_security::errSecSuccess => Ok(()),
        objc2_security::errSecDuplicateItem => Err(AddFailure::Duplicate),
        other => Err(AddFailure::Error(classify_status(other))),
    }
}

fn sec_update_empty(
    service: &str,
    account: &str,
    scope: Option<ScopeKeychain<'_>>,
) -> Result<(), UpdateFailure> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let return_ref = CFBoolean::new(true);
    let keys = [
        sec_key(key_class),
        sec_key(key_service),
        sec_key(key_account),
        sec_key(key_return_ref),
        sec_key(key_match_limit),
    ];
    let values: [&CFType; 5] = [
        sec_key(val_generic_password).as_ref(),
        service.as_ref(),
        account.as_ref(),
        return_ref.as_ref(),
        sec_key(val_match_limit_one).as_ref(),
    ];
    #[cfg(test)]
    let search_list = scope.map(|kc| CFArray::from_objects(&[kc]));
    #[cfg(test)]
    let extra = search_list
        .as_ref()
        .map(|list| (sec_key(key_match_search_list), list.as_ref()));
    #[cfg(not(test))]
    let extra = {
        let _ = scope;
        None
    };

    let query = scoped_dict(&keys, &values, extra);
    let mut raw: *const CFType = null();
    // SAFETY: `query` is a valid CFDictionary; `raw` receives a +1 retained SecKeychainItemRef
    // on `errSecSuccess`. Requesting only `kSecReturnRef` does not read the existing secret.
    let status = unsafe { SecItemCopyMatching(query.as_opaque(), &raw mut raw) };
    if status == errSecItemNotFound {
        return Err(UpdateFailure::NotFound);
    }
    if status != errSecSuccess {
        return Err(UpdateFailure::Error(classify_status(status)));
    }
    let Some(ptr) = NonNull::new(raw.cast_mut()) else {
        return Err(UpdateFailure::Error(SecretError::Failed));
    };
    // SAFETY: `SecItemCopyMatching` returned `errSecSuccess` with a non-null owned CFTypeRef.
    let found = unsafe { CFRetained::from_raw(ptr) };
    let Ok(item) = found.downcast::<SecKeychainItem>() else {
        return Err(UpdateFailure::Error(SecretError::Failed));
    };
    #[expect(
        deprecated,
        reason = "SecItemUpdate on macOS file-based keychains skips zero-length kSecValueData updates while returning errSecSuccess; SecKeychainItemModifyAttributesAndData with length 0 and a non-null pointer clears the secret in place while preserving the item and its ACL"
    )]
    // SAFETY: `item` is a valid SecKeychainItemRef; null `attr_list` leaves attributes and ACL
    // unchanged, and length 0 with non-null `&EMPTY_SECRET_BYTE` replaces the data with 0 bytes.
    let modify_status = unsafe {
        item.modify_attributes_and_data(null(), 0, (&raw const EMPTY_SECRET_BYTE).cast::<c_void>())
    };
    match modify_status {
        objc2_security::errSecSuccess => Ok(()),
        objc2_security::errSecItemNotFound => Err(UpdateFailure::NotFound),
        other => Err(UpdateFailure::Error(classify_status(other))),
    }
}

fn sec_update(
    service: &str,
    account: &str,
    label: &str,
    secret: &[u8],
    scope: Option<ScopeKeychain<'_>>,
) -> Result<(), UpdateFailure> {
    if secret.is_empty() {
        return sec_update_empty(service, account, scope);
    }
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let label = CFString::from_str(label);
    let data = CFData::from_bytes(secret);
    let query_keys = [
        sec_key(key_class),
        sec_key(key_service),
        sec_key(key_account),
    ];
    let query_values: [&CFType; 3] = [
        sec_key(val_generic_password).as_ref(),
        service.as_ref(),
        account.as_ref(),
    ];
    #[cfg(test)]
    let search_list = scope.map(|kc| CFArray::from_objects(&[kc]));
    #[cfg(test)]
    let extra = search_list
        .as_ref()
        .map(|list| (sec_key(key_match_search_list), list.as_ref()));
    #[cfg(not(test))]
    let extra = {
        let _ = scope;
        None
    };

    let query = scoped_dict(&query_keys, &query_values, extra);
    let update_keys = [sec_key(key_label), sec_key(key_value_data)];
    let update_values: [&CFType; 2] = [label.as_ref(), data.as_ref()];
    let updates = CFDictionary::<CFString, CFType>::from_slices(&update_keys, &update_values);
    // SAFETY: Both `query` and `updates` are valid CFDictionaries with CFString keys and CFType values.
    let status = unsafe { SecItemUpdate(query.as_opaque(), updates.as_opaque()) };
    match status {
        objc2_security::errSecSuccess => Ok(()),
        objc2_security::errSecItemNotFound => Err(UpdateFailure::NotFound),
        other => Err(UpdateFailure::Error(classify_status(other))),
    }
}

fn sec_delete(
    service: &str,
    account: &str,
    scope: Option<ScopeKeychain<'_>>,
) -> Result<(), SecretError> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let keys = [
        sec_key(key_class),
        sec_key(key_service),
        sec_key(key_account),
    ];
    let values: [&CFType; 3] = [
        sec_key(val_generic_password).as_ref(),
        service.as_ref(),
        account.as_ref(),
    ];
    #[cfg(test)]
    let search_list = scope.map(|kc| CFArray::from_objects(&[kc]));
    #[cfg(test)]
    let extra = search_list
        .as_ref()
        .map(|list| (sec_key(key_match_search_list), list.as_ref()));
    #[cfg(not(test))]
    let extra = {
        let _ = scope;
        None
    };

    let query = scoped_dict(&keys, &values, extra);
    // SAFETY: `query` is a valid CFDictionary with CFString keys and CFType values.
    let status = unsafe { SecItemDelete(query.as_opaque()) };
    match status {
        objc2_security::errSecSuccess | objc2_security::errSecItemNotFound => Ok(()),
        other => Err(classify_status(other)),
    }
}

#[cfg(test)]
mod tests;
