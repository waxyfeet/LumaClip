use anyhow::{anyhow, Context, Result};
use keyring::Entry;

const SERVICE_NAME: &str = "LumaClip";
/// Windows Credential Manager `CRED_MAX_CREDENTIAL_BLOB_SIZE` is 5 * 512 = 2560 bytes (UTF-16LE).
pub const MAX_CRED_UTF16_BYTES: usize = 2560;

pub fn validate_secret_length(key: &str, value: &str) -> Result<()> {
    let utf16_bytes = value.encode_utf16().count() * 2;
    if utf16_bytes > MAX_CRED_UTF16_BYTES {
        return Err(anyhow!(
            "Secret '{key}' exceeds Windows Credential Manager maximum size ({utf16_bytes} > {MAX_CRED_UTF16_BYTES} UTF-16 bytes)"
        ));
    }
    Ok(())
}

pub fn save_secret(key: &str, value: &str) -> Result<()> {
    validate_secret_length(key, value)?;
    let entry = Entry::new(SERVICE_NAME, key).context("Failed to open Windows Credential Manager")?;
    entry
        .set_password(value)
        .with_context(|| format!("Failed to store secret '{key}' in Credential Manager"))?;
    Ok(())
}

pub fn load_secret(key: &str) -> Result<Option<String>> {
    let entry = Entry::new(SERVICE_NAME, key).context("Failed to open Windows Credential Manager")?;
    match entry.get_password() {
        Ok(pw) => Ok(Some(pw)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn delete_secret(key: &str) -> Result<()> {
    let entry = Entry::new(SERVICE_NAME, key)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_utf16_2560_byte_limit() {
        let exact_ascii = "a".repeat(1280); // 1280 * 2 = 2560 bytes
        assert!(validate_secret_length("test_key", &exact_ascii).is_ok());

        let too_long_ascii = "a".repeat(1281); // 1281 * 2 = 2562 bytes
        let err = save_secret("test_key", &too_long_ascii).unwrap_err();
        assert!(err.to_string().contains("2560"));

        // Non-BMP emoji takes 2 UTF-16 code units = 4 bytes per char (641 * 4 = 2564 > 2560)
        let surrogate_over = "🎮".repeat(641);
        assert!(save_secret("test_key", &surrogate_over).is_err());
    }

    /// Regression test: with keyring's mock store (no platform feature enabled) every `Entry`
    /// has its own private in-memory value, so a secret saved through one entry is never
    /// visible through another. A save -> load -> delete round-trip across separate `Entry`
    /// instances only passes against the real Windows Credential Manager.
    #[cfg(windows)]
    #[test]
    fn secret_round_trips_through_windows_credential_manager() {
        let key = format!("lumaclip_test_roundtrip_{}", std::process::id());
        let _ = delete_secret(&key);

        assert_eq!(load_secret(&key).unwrap(), None);
        save_secret(&key, "s3cret-value").unwrap();
        let loaded = load_secret(&key);
        // Always clean up before asserting so a failure does not leave a stray credential.
        let deleted = delete_secret(&key);
        assert_eq!(loaded.unwrap().as_deref(), Some("s3cret-value"));
        deleted.unwrap();
        assert_eq!(load_secret(&key).unwrap(), None);
    }
}
