mod client;
mod connect;
pub mod oidc;

pub use client::{Damap, DmpListItem, InstanceConfig};
pub use connect::{Login, log_in, reach};
