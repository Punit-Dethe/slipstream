//! macOS secret sealing (Keychain-backed 256-bit key + ChaCha20-Poly1305) and Touch ID / passcode
//! authentication via `LocalAuthentication` (`LAContext`).

use std::{ffi::c_void, ptr::null_mut, sync::mpsc};

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_foundation::NSString;
use rand::RngCore;

use crate::{PlatformError, Result};

const ENVELOPE_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const KEYCHAIN_SERVICE: &str = "app.slipstream.shelf";
const KEYCHAIN_ACCOUNT: &str = "secret-master-key";

const ERR_SEC_SUCCESS: i32 = 0;
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;

/// `LAPolicyDeviceOwnerAuthentication` (Touch ID, Apple Watch, or device passcode).
const LA_POLICY_DEVICE_OWNER_AUTH: isize = 2;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: *const c_void;
    static kSecClassGenericPassword: *const c_void;
    static kSecAttrService: *const c_void;
    static kSecAttrAccount: *const c_void;
    static kSecAttrAccessible: *const c_void;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: *const c_void;
    static kSecValueData: *const c_void;
    static kSecReturnData: *const c_void;
    static kSecMatchLimit: *const c_void;
    static kSecMatchLimitOne: *const c_void;

    fn SecItemCopyMatching(query: *const c_void, result: *mut *const c_void) -> i32;
    fn SecItemAdd(attributes: *const c_void, result: *mut *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: bool,
    ) -> *const c_void;
    fn CFDataCreate(alloc: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
    fn CFDataGetLength(the_data: *const c_void) -> isize;
    fn CFDataGetBytePtr(the_data: *const c_void) -> *const u8;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "LocalAuthentication", kind = "framework")]
unsafe extern "C" {}

struct CfRef(*const c_void);
impl Drop for CfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(s: &str) -> Result<CfRef> {
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    let ptr = unsafe {
        CFStringCreateWithBytes(
            null_mut(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            false,
        )
    };
    if ptr.is_null() {
        Err(PlatformError::Os {
            op: "CFStringCreateWithBytes",
            code: -1,
        })
    } else {
        Ok(CfRef(ptr))
    }
}

fn keychain_load_key() -> Result<Option<[u8; KEY_LEN]>> {
    let service = cf_string(KEYCHAIN_SERVICE)?;
    let account = cf_string(KEYCHAIN_ACCOUNT)?;
    let keys = unsafe {
        [
            kSecClass,
            kSecAttrService,
            kSecAttrAccount,
            kSecReturnData,
            kSecMatchLimit,
        ]
    };
    let values = unsafe {
        [
            kSecClassGenericPassword,
            service.0,
            account.0,
            kCFBooleanTrue,
            kSecMatchLimitOne,
        ]
    };
    let dict = CfRef(unsafe {
        CFDictionaryCreate(
            null_mut(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    });
    if dict.0.is_null() {
        return Err(PlatformError::Os {
            op: "CFDictionaryCreate",
            code: -1,
        });
    }
    let mut out: *const c_void = null_mut();
    let status = unsafe { SecItemCopyMatching(dict.0, &mut out) };
    if status == ERR_SEC_ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != ERR_SEC_SUCCESS || out.is_null() {
        return Err(PlatformError::Os {
            op: "SecItemCopyMatching",
            code: i64::from(status),
        });
    }
    let data = CfRef(out);
    let len = unsafe { CFDataGetLength(data.0) };
    if len != KEY_LEN as isize {
        return Err(PlatformError::InvalidArgument(
            "unexpected keychain secret key length".into(),
        ));
    }
    let ptr = unsafe { CFDataGetBytePtr(data.0) };
    let mut key = [0u8; KEY_LEN];
    unsafe {
        std::ptr::copy_nonoverlapping(ptr, key.as_mut_ptr(), KEY_LEN);
    }
    Ok(Some(key))
}

fn keychain_store_key(key: &[u8; KEY_LEN]) -> Result<()> {
    let service = cf_string(KEYCHAIN_SERVICE)?;
    let account = cf_string(KEYCHAIN_ACCOUNT)?;
    let data = CfRef(unsafe { CFDataCreate(null_mut(), key.as_ptr(), key.len() as isize) });
    if data.0.is_null() {
        return Err(PlatformError::Os {
            op: "CFDataCreate",
            code: -1,
        });
    }
    let keys = unsafe {
        [
            kSecClass,
            kSecAttrService,
            kSecAttrAccount,
            kSecAttrAccessible,
            kSecValueData,
        ]
    };
    let values = unsafe {
        [
            kSecClassGenericPassword,
            service.0,
            account.0,
            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            data.0,
        ]
    };
    let dict = CfRef(unsafe {
        CFDictionaryCreate(
            null_mut(),
            keys.as_ptr(),
            values.as_ptr(),
            keys.len() as isize,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    });
    if dict.0.is_null() {
        return Err(PlatformError::Os {
            op: "CFDictionaryCreate",
            code: -1,
        });
    }
    let status = unsafe { SecItemAdd(dict.0, null_mut()) };
    if status == ERR_SEC_SUCCESS || status == ERR_SEC_DUPLICATE_ITEM {
        Ok(())
    } else {
        Err(PlatformError::Os {
            op: "SecItemAdd",
            code: i64::from(status),
        })
    }
}

fn get_or_create_key() -> Result<[u8; KEY_LEN]> {
    if let Some(key) = keychain_load_key()? {
        return Ok(key);
    }
    let mut key = [0u8; KEY_LEN];
    rand::rngs::OsRng.fill_bytes(&mut key);
    keychain_store_key(&key)?;
    // Re-read in case another process/thread raced and stored first.
    if let Some(stored) = keychain_load_key()? {
        zero_bytes(&mut key);
        return Ok(stored);
    }
    Ok(key)
}

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

pub(crate) fn seal_secret(plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut key = get_or_create_key()?;
    let cipher = ChaCha20Poly1305::new((&key).into());
    zero_bytes(&mut key);

    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| PlatformError::Io(std::io::Error::other("secret encryption failed")))?;

    let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub(crate) fn unseal_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < 1 + NONCE_LEN + 16 || sealed[0] != ENVELOPE_VERSION {
        return Err(PlatformError::InvalidArgument(
            "invalid sealed secret envelope".into(),
        ));
    }
    let Some(mut key) = keychain_load_key()? else {
        return Err(PlatformError::Os {
            op: "SecItemCopyMatching",
            code: i64::from(ERR_SEC_ITEM_NOT_FOUND),
        });
    };
    let cipher = ChaCha20Poly1305::new((&key).into());
    zero_bytes(&mut key);

    let nonce = Nonce::from_slice(&sealed[1..1 + NONCE_LEN]);
    let plaintext = cipher
        .decrypt(nonce, &sealed[1 + NONCE_LEN..])
        .map_err(|_| PlatformError::Io(std::io::Error::other("secret decryption failed")))?;
    Ok(plaintext)
}

/// Prompt the user via Touch ID / device passcode (`LAContext` `LAPolicyDeviceOwnerAuthentication`).
pub(crate) fn authenticate_secret_access(reason: &str) -> Result<bool> {
    objc2::rc::autoreleasepool(|_| {
        let cls = class!(LAContext);
        let ctx: Option<Retained<AnyObject>> = unsafe { msg_send![cls, new] };
        let Some(ctx) = ctx else {
            return Err(PlatformError::Unsupported(
                "LocalAuthentication context unavailable",
            ));
        };
        let mut err: *mut AnyObject = null_mut();
        let err_ptr: *mut *mut AnyObject = &mut err;
        let can_eval: bool = unsafe {
            msg_send![&*ctx, canEvaluatePolicy: LA_POLICY_DEVICE_OWNER_AUTH, error: err_ptr]
        };
        if !can_eval {
            return Err(PlatformError::Unsupported(
                "Touch ID or device passcode is unavailable",
            ));
        }
        let ns_reason = NSString::from_str(reason);
        let (tx, rx) = mpsc::channel::<bool>();
        let reply =
            block2::RcBlock::new(move |success: objc2::runtime::Bool, _err: *mut AnyObject| {
                let _ = tx.send(success.as_bool());
            });
        unsafe {
            let _: () = msg_send![
                &*ctx,
                evaluatePolicy: LA_POLICY_DEVICE_OWNER_AUTH,
                localizedReason: &*ns_reason,
                reply: &*reply
            ];
        }
        Ok(rx.recv().unwrap_or(false))
    })
}
