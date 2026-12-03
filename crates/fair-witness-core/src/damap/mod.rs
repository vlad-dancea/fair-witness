use anyhow::Result;

mod client;
mod connect;
mod oidc;

pub(crate) use client::first_title;
pub use client::{Damap, DmpListItem, InstanceConfig};
pub use connect::{Login, log_in, log_out, reach};

/// How logging in to DAMAP tells the person in front of the screen how it goes.
pub trait Notices: Sync {
    /// Tells them how the login goes, such as which DAMAP it reached.
    fn notice(&self, message: &str);
}

/// What logging in to DAMAP asks of the person in front of the screen.
pub trait Prompts: Notices {
    /// Asks them to confirm `code` at `link` in the browser.
    fn confirm_code(&self, link: &str, code: &str);
    fn username_and_password(&self) -> Result<(String, String)>;
    /// Asks whether to keep the saved session, or to log in again, such as with another account.
    fn stay_logged_in(&self) -> Result<bool>;
}
