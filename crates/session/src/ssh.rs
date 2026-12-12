use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// A literal OpenSSH host alias selected by the user when opening a pane.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(try_from = "String")]
pub struct SshHost(String);

impl SshHost {
    pub const EXECUTABLE: &str = "ssh.exe";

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_ssh_host_implements_std_error_and_display() {
        let err = "-o".parse::<SshHost>().unwrap_err();
        assert_eq!(err, InvalidSshHost);
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.to_string().contains("SSH host alias"));
    }
}
