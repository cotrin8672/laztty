use serde::{Deserialize, Serialize};
use std::str::FromStr;

pub const SSH_EXECUTABLE: &str = "ssh.exe";

/// A literal OpenSSH host alias selected by the user when opening a pane.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(try_from = "String")]
pub struct SshHost(String);

impl SshHost {
    pub const EXECUTABLE: &str = SSH_EXECUTABLE;

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn command(&self) -> Vec<String> {
        vec![Self::EXECUTABLE.into(), self.0.clone()]
    }
}

/// Returned when a string is not a valid OpenSSH host alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "expected an SSH host alias using letters, digits, dots, underscores or hyphens, with no leading hyphen"
)]
pub struct InvalidSshHost;

impl TryFrom<String> for SshHost {
    type Error = InvalidSshHost;

    fn try_from(host: String) -> Result<Self, Self::Error> {
        if host.is_empty()
            || host.starts_with('-')
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(InvalidSshHost);
        }
        Ok(Self(host))
    }
}

impl FromStr for SshHost {
    type Err = InvalidSshHost;

    fn from_str(host: &str) -> Result<Self, Self::Err> {
        Self::try_from(host.to_owned())
    }
}

/// An OpenSSH destination (e.g. `user@host`, IPv6 address, or host alias) used
/// for session transport connections.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(try_from = "String")]
pub struct SshDestination(String);

impl SshDestination {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returned when a string is not a valid OpenSSH destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("expected an OpenSSH destination or host alias")]
pub struct InvalidSshDestination;

impl TryFrom<String> for SshDestination {
    type Error = InvalidSshDestination;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if !value.is_empty()
            && !value.starts_with('-')
            && !value.contains(|c: char| c.is_whitespace() || c.is_control())
        {
            Ok(Self(value))
        } else {
            Err(InvalidSshDestination)
        }
    }
}

impl FromStr for SshDestination {
    type Err = InvalidSshDestination;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::try_from(value.to_owned())
    }
}

impl From<SshHost> for SshDestination {
    fn from(host: SshHost) -> Self {
        Self(host.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_ssh_host_implements_std_error_and_display() {
        let err = "-o".parse::<SshHost>().unwrap_err();
        assert_eq!(err, InvalidSshHost);
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.to_string().contains("SSH host alias"));
        assert!("user@example".parse::<SshHost>().is_err());
    }

    #[test]
    fn ssh_destination_accepts_user_at_host_and_ipv6_and_converts_from_host() {
        let destination: SshDestination = "user@example".parse().unwrap();
        assert_eq!(destination.as_str(), "user@example");
        let ipv6: SshDestination = "user@[::1]".parse().unwrap();
        assert_eq!(ipv6.as_str(), "user@[::1]");

        let host: SshHost = "prod-box_1.internal".parse().unwrap();
        let converted = SshDestination::from(host);
        assert_eq!(converted.as_str(), "prod-box_1.internal");

        for invalid in ["", "-oProxyCommand=x", "x y", "x\n"] {
            let err = invalid.parse::<SshDestination>().unwrap_err();
            assert_eq!(err, InvalidSshDestination, "{invalid:?}");
        }
    }
}
