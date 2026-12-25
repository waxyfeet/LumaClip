//! Commands for the Discord channels that clips can be posted to.

use crate::*;
use lumaclip_upload::discord::server_of;
use lumaclip_upload::DiscordError;

/// What the address of a channel is kept under in Windows' own store for passwords.
pub(crate) fn secret_name(channel_id: &str) -> String {
    format!("discord_webhook_{channel_id}")
}

/// Adds a channel. Discord is asked whether its address works: here, because the user has
/// pressed Add, and before a post, but at no other time.
#[tauri::command]
pub(crate) async fn save_discord_webhook(
    state: State<'_, StudioState>,
    name: String,
    webhook_url: String,
) -> Result<DiscordWebhookTarget, String> {
    let address = webhook_url.trim().to_string();
    validate_discord_webhook_url(&address).map_err(|e| format!("{e:#}"))?;
    let (paths, recorder) = (state.paths.clone(), Arc::clone(&state.recorder));
    tokio::task::spawn_blocking(move || {
        let asked = server_of(&address, &AtomicBool::new(false)).map(|_| ());
        if let Err(e) = &asked {
            tracing::warn!("The address of a new channel could not be checked: {e:?}");
        }
        let unchecked = goes_in(asked)?;
        let channel = DiscordWebhookTarget {
            id: Uuid::new_v4().to_string(),
            name: name.trim().to_string(),
            has_secret: true,
        };
        let mut cfg = load_config_for(&paths)?;
        let secret = secret_name(&channel.id);
        save_secret(&secret, &address).map_err(|e| format!("Windows did not keep the address: {e:#}"))?;
        cfg.upload.discord_webhooks.push(channel.clone());
        if let Err(e) = recorder.update_config(cfg) {
            let _ = delete_secret(&secret);
            return Err(format!("{e:#}"));
        }
        if let Some(why) = unchecked {
            tray::balloon("The channel is added", why);
        }
        Ok(channel)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whether a new address goes in, by what Discord said about it. Only one that Discord does
/// not know stays out; `Some`: what to say about one that could not be checked.
fn goes_in(asked: Result<(), DiscordError>) -> Result<Option<&'static str>, String> {
    match asked {
        Ok(()) => Ok(None),
        Err(DiscordError::AddressGone) => {
            Err("Discord does not know this address. It may have been deleted there, or a piece of it is missing: copy it again.".into())
        }
        Err(DiscordError::NoConnection(_)) => {
            Ok(Some("Discord could not be reached, so its address has not been checked."))
        }
        Err(_) => Ok(Some("Discord gave no clear answer, so its address has not been checked.")),
    }
}

/// Forgets a channel and its address. After an error it is still there, as it was.
#[tauri::command]
pub(crate) async fn delete_discord_webhook(state: State<'_, StudioState>, id: String) -> Result<(), String> {
    validate_safe_id(&id, "webhook_id")?;
    let (paths, recorder) = (state.paths.clone(), Arc::clone(&state.recorder));
    tokio::task::spawn_blocking(move || {
        forget_channel(load_config_for(&paths)?, &id, |cfg| recorder.update_config(cfg), delete_secret)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The settings come first: a channel without an address only fails to post, but an address
/// without a channel would stay in Windows for good, and nobody would know of it. So when
/// the address does not go, the channel comes back.
fn forget_channel(
    before: AppConfig,
    id: &str,
    save: impl Fn(AppConfig) -> anyhow::Result<()>,
    delete: impl FnOnce(&str) -> anyhow::Result<()>,
) -> Result<(), String> {
    let mut after = before.clone();
    after.upload.discord_webhooks.retain(|w| w.id != id);
    save(after).map_err(|e| format!("The settings could not be saved: {e:#}"))?;
    let secret = secret_name(id);
    let Err(why) = delete(&secret) else {
        return Ok(());
    };
    tracing::warn!("The address of a channel could not be deleted: {why:#}");
    Err(match save(before) {
        Ok(()) => "Windows did not let LumaClip delete its address. Try again.".into(),
        Err(e) => {
            tracing::warn!("The channel could not be put back: {e:#}");
            format!("Windows did not let LumaClip delete its address. Delete \"{secret}.LumaClip\" in Windows' Credential Manager.")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_an_address_that_discord_does_not_know_stays_out() {
        assert_eq!(goes_in(Ok(())), Ok(None));
        assert!(goes_in(Err(DiscordError::AddressGone)).is_err());
        for unsure in [DiscordError::NoConnection("dns".into()), DiscordError::TooMany { wait_secs: 9 }] {
            assert!(goes_in(Err(unsure)).unwrap().unwrap().ends_with("has not been checked."));
        }
    }

    /// Runs [`forget_channel`] on a list of two and gives back what the settings hold after it.
    fn forget(save_works: &[bool], delete_works: bool) -> (Result<(), String>, Vec<String>) {
        let mut config = AppConfig::default_with_clips_dir(PathBuf::from("clips"));
        config.upload.discord_webhooks = ["a", "b"]
            .map(|id| DiscordWebhookTarget { id: id.into(), name: format!("#{id}"), has_secret: true })
            .to_vec();
        let kept = RefCell::new(config.clone());
        let mut turns = save_works.iter();
        let turns = RefCell::new(&mut turns);
        let done = forget_channel(
            config,
            "a",
            |cfg| {
                anyhow::ensure!(*turns.borrow_mut().next().unwrap(), "read-only");
                kept.replace(cfg);
                Ok(())
            },
            |secret| {
                assert_eq!(secret, "discord_webhook_a");
                anyhow::ensure!(delete_works, "access denied");
                Ok(())
            },
        );
        let left = kept.borrow().upload.discord_webhooks.iter().map(|w| w.id.clone()).collect();
        (done, left)
    }

    #[test]
    fn a_channel_goes_with_its_address_or_not_at_all() {
        assert_eq!(forget(&[true], true), (Ok(()), vec!["b".to_string()]));
        // The settings cannot be written: the address is not touched.
        let (done, left) = forget(&[false], true);
        assert!(done.is_err() && left == ["a", "b"]);
        // The address stays: so does the channel, and both can go at the next try.
        let (done, left) = forget(&[true, true], false);
        assert!(done.unwrap_err().ends_with("Try again.") && left == ["a", "b"]);
        // Neither: the user is told where to find it.
        let (done, left) = forget(&[true, false], false);
        assert!(done.unwrap_err().contains("discord_webhook_a.LumaClip") && left == ["b"]);
    }
}
