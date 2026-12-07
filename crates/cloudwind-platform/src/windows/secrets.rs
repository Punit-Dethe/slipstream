//! Windows secret sealing (DPAPI) and user verification (Windows Hello / CredUI).

use std::ptr::{null, null_mut};

use windows::Win32::Security::Credentials::{
    CredUIPromptForWindowsCredentialsW, CREDUIWIN_ENUMERATE_CURRENT_USER, CREDUI_INFOW,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows_core::{HSTRING, PCWSTR};
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_CANCELLED, ERROR_SUCCESS},
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

use super::last_error;
use crate::{PlatformError, Result};

const DPAPI_ENTROPY: &[u8] = b"slipstream.shelf.secret.v1";

/// Encrypt `plaintext` using Windows DPAPI scoped to the current user (`CRYPTPROTECT_UI_FORBIDDEN`).
pub(crate) fn seal_secret(plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| PlatformError::InvalidArgument("secret payload is too large".into()))?,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut entropy = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &mut input,
            null(),
            &mut entropy,
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(last_error("CryptProtectData"));
    }
    let sealed = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    if !output.pbData.is_null() {
        unsafe {
            LocalFree(output.pbData as _);
        }
    }
    Ok(sealed)
}

/// Decrypt a DPAPI blob produced by [`seal_secret`].
pub(crate) fn unseal_secret(sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "sealed secret blob is empty".into(),
        ));
    }
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(sealed.len())
            .map_err(|_| PlatformError::InvalidArgument("sealed secret blob is too large".into()))?,
        pbData: sealed.as_ptr() as *mut u8,
    };
    let mut entropy = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &mut input,
            null_mut(),
            &mut entropy,
            null_mut(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(last_error("CryptUnprotectData"));
    }
    let plaintext = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        let slice = unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
        let copy = slice.to_vec();
        // Zero DPAPI output buffer before returning it to the heap.
        for byte in slice.iter_mut() {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        copy
    };
    if !output.pbData.is_null() {
        unsafe {
            LocalFree(output.pbData as _);
        }
    }
    Ok(plaintext)
}

/// Prompt the user with Windows Hello (`UserConsentVerifier`) when available, falling back to
/// Windows Credentials UI (`CredUIPromptForWindowsCredentialsW`).
///
/// Must be called on a worker thread so the UI never blocks.
pub(crate) fn authenticate_secret_access(reason: &str) -> Result<bool> {
    if let Some(verified) = try_windows_hello(reason) {
        return Ok(verified);
    }
    prompt_credui(reason)
}

fn try_windows_hello(reason: &str) -> Option<bool> {
    use windows::Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
    };

    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(com_ok);

    let avail = UserConsentVerifier::CheckAvailabilityAsync()
        .ok()?
        .join()
        .ok()?;
    if avail != UserConsentVerifierAvailability::Available {
        return None;
    }
    let msg = HSTRING::from(reason);
    let verdict = UserConsentVerifier::RequestVerificationAsync(&msg)
        .ok()?
        .join()
        .ok()?;
    Some(verdict == UserConsentVerificationResult::Verified)
}

fn prompt_credui(reason: &str) -> Result<bool> {
    let caption: Vec<u16> = "Slipstream\0".encode_utf16().collect();
    let message: Vec<u16> = format!("{reason}\0").encode_utf16().collect();
    let ui = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: windows::Win32::Foundation::HWND::default(),
        pszMessageText: PCWSTR(message.as_ptr()),
        pszCaptionText: PCWSTR(caption.as_ptr()),
        hbmBanner: windows::Win32::Graphics::Gdi::HBITMAP::default(),
    };
    let mut auth_package: u32 = 0;
    let mut out_buf: *mut core::ffi::c_void = null_mut();
    let mut out_size: u32 = 0;
    let mut save = windows_core::BOOL(0);

    let code = unsafe {
        CredUIPromptForWindowsCredentialsW(
            Some(&ui),
            0,
            &mut auth_package,
            None,
            0,
            &mut out_buf,
            &mut out_size,
            Some(&mut save),
            CREDUIWIN_ENUMERATE_CURRENT_USER,
        )
    };

    if !out_buf.is_null() {
        if out_size > 0 {
            let slice =
                unsafe { std::slice::from_raw_parts_mut(out_buf.cast::<u8>(), out_size as usize) };
            for byte in slice.iter_mut() {
                unsafe { std::ptr::write_volatile(byte, 0) };
            }
        }
        unsafe { CoTaskMemFree(Some(out_buf)) };
    }

    if code == ERROR_SUCCESS {
        Ok(true)
    } else if code == ERROR_CANCELLED {
        Ok(false)
    } else {
        Err(PlatformError::Os {
            op: "CredUIPromptForWindowsCredentialsW",
            code: i64::from(code),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_seals_and_unseals_without_leaking_plaintext() {
        let secret = b"sk-proj-dpapi-roundtrip-secret-1234567890";
        let sealed = seal_secret(secret).expect("DPAPI seal");
        assert!(!sealed.windows(secret.len()).any(|w| w == secret));
        let unsealed = unseal_secret(&sealed).expect("DPAPI unseal");
        assert_eq!(unsealed, secret);
    }

    #[test]
    fn dpapi_rejects_empty_and_tampered_blobs() {
        assert!(unseal_secret(&[]).is_err());
        let mut sealed = seal_secret(b"top-secret-token").unwrap();
        if let Some(last) = sealed.last_mut() {
            *last ^= 0xFF;
        }
        assert!(unseal_secret(&sealed).is_err());
    }
}
