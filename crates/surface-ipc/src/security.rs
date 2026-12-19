use anyhow::{Context, Result};
use laztty_win_ipc::security::create_private_directory;
use std::path::Path;

pub(super) fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut random = [0u8; N];
    getrandom::fill(&mut random).context("fill random bytes from the system")?;
    Ok(random)
}

pub(super) fn create_socket_directory(path: &Path) -> Result<()> {
    create_private_directory(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use laztty_win_ipc::security::test_support::assert_single_user_dacl;

    #[test]
    fn kernel_socket_file_and_directory_have_a_single_user_ace() {
        let socket = super::super::socket::Endpoint::bind(std::sync::Arc::new(|_| {})).unwrap();
        let env = socket.child_env();
        let path = Path::new(&env[0].1);
        assert_single_user_dacl(path);
        assert_single_user_dacl(path.parent().unwrap());
    }
}
