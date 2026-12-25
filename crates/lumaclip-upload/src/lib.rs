pub mod discord;
pub mod secrets;

pub use discord::{validate_discord_webhook_url, DiscordError, Posted, Sending};
pub use secrets::{delete_secret, load_secret, save_secret};
