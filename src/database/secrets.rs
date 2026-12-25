//! Passwords. They are kept by Windows and nowhere else; on other systems, and
//! where the user does not want them kept, they live as long as the program.

use std::{collections::HashMap, sync::Mutex};

static KNOWN: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Whether the system keeps passwords.
pub fn remembers() -> bool {
    cfg!(windows)
}

/// The password of the source called `id`, if it is known.
pub fn password(id: &str) -> Option<String> {
    let known = KNOWN.lock().unwrap().as_ref().and_then(|known| known.get(id).cloned());
    // Tests leave alone what the user keeps.
    known.or_else(|| if cfg!(test) { None } else { store::read(&target(id)) })
}

/// Remembers a password, `for_good` also after the program ends.
pub fn keep(id: &str, password: &str, for_good: bool) -> anyhow::Result<()> {
    KNOWN.lock().unwrap().get_or_insert_default().insert(id.into(), password.into());
    match for_good && !cfg!(test) {
        true => store::write(&target(id), password),
        false => Ok(()),
    }
}

/// Forgets a password that was only typed; what the system keeps stays there.
pub fn forget_typed(id: &str) {
    KNOWN.lock().unwrap().get_or_insert_default().remove(id);
}

pub fn forget(id: &str) {
    KNOWN.lock().unwrap().get_or_insert_default().remove(id);
    if !cfg!(test) {
        store::delete(&target(id));
    }
}

fn target(id: &str) -> String {
    format!("RiderCraft/database/{id}")
}

#[cfg(windows)]
mod store {
    use std::{ffi::c_void, ptr, slice};

    use anyhow::Context as _;
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub fn read(target: &str) -> Option<String> {
        let mut found: *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: the name ends in zero, and what Windows gives is freed after it is copied.
        unsafe {
            if CredReadW(wide(target).as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) == 0 {
                return None;
            }
            let (bytes, length) = ((*found).CredentialBlob, (*found).CredentialBlobSize as usize);
            let bytes = if length == 0 { Vec::new() } else { slice::from_raw_parts(bytes, length).to_vec() };
            CredFree(found as *const c_void);
            String::from_utf8(bytes).ok()
        }
    }

    pub fn write(target: &str, secret: &str) -> anyhow::Result<()> {
        let (mut name, mut bytes) = (wide(target), secret.as_bytes().to_vec());
        // SAFETY: every field may be zero, and what is pointed to outlives the call.
        let done = unsafe {
            let mut credential: CREDENTIALW = std::mem::zeroed();
            credential.Type = CRED_TYPE_GENERIC;
            credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
            credential.TargetName = name.as_mut_ptr();
            credential.CredentialBlobSize = bytes.len() as u32;
            credential.CredentialBlob = bytes.as_mut_ptr();
            CredWriteW(&credential, 0)
        };
        if done == 0 {
            return Err(std::io::Error::last_os_error()).context("Windows did not keep the password");
        }
        Ok(())
    }

    pub fn delete(target: &str) {
        // SAFETY: the name ends in zero.
        unsafe { CredDeleteW(wide(target).as_ptr(), CRED_TYPE_GENERIC, 0) };
    }
}

#[cfg(not(windows))]
mod store {
    pub fn read(_: &str) -> Option<String> {
        None
    }

    pub fn write(_: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn delete(_: &str) {}
}

#[cfg(test)]
mod tests {
    use super::{forget, keep, password, store};

    #[test]
    fn passwords_last_until_they_are_forgotten() {
        assert_eq!(password("one"), None);
        keep("one", "secret", true).unwrap();
        assert_eq!(password("one").as_deref(), Some("secret"));
        forget("one");
        assert_eq!(password("one"), None);
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "writes to Windows' credential store, and cleans up"]
    fn windows_keeps_passwords() {
        let target = format!("RiderCraft/test/{}", std::process::id());
        assert_eq!(store::read(&target), None);
        store::write(&target, "sécret").unwrap();
        let read = store::read(&target);
        store::delete(&target);
        assert_eq!((read.as_deref(), store::read(&target)), (Some("sécret"), None));
    }
}
