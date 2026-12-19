//! Trust boundary for a split Windows runtime. This is not a legacy manifest reader.
//! A verified manifest authenticates expected hashes, not the files on disk.

use anyhow::{Context, Result, ensure};
use data_encoding::HEXLOWER;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[cfg(windows)]
mod identity;
#[cfg(windows)]
pub use identity::FileIdentity;
#[cfg(windows)]
mod pinned;
#[cfg(windows)]
pub use pinned::{PinnedRuntime, pin_file, sha256};

#[cfg(test)]
mod tests;

pub const MANIFEST: &str = "laztty-runtime.json";
pub const SIGNATURE: &str = "laztty-runtime.sig";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

impl Role {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Client => "laztty.exe",
            Self::Server => "laztty-server.exe",
        }
    }
}

// A struct rejects duplicate fields, unlike a map that silently keeps the last one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    #[serde(rename = "laztty.exe")]
    client: String,
    #[serde(rename = "conpty.dll")]
    conpty: String,
    #[serde(rename = "OpenConsole.exe")]
    console: String,
    #[serde(rename = "laztty-server.exe")]
    server: String,
}

pub struct VerifiedManifest {
    hashes: Manifest,
    generation: String,
}

impl VerifiedManifest {
    /// Verify the original JSON bytes, not a reserialization. The caller must
    /// pin public keys in the build, never in the package or its environment.
    /// An empty key set rejects every package. Never retry as legacy on error.
    pub fn verify(bytes: &[u8], signature: &[u8], pins: &'static [[u8; 32]]) -> Result<Self> {
        ensure!(bytes.len() <= 4096, "oversized runtime manifest");
        let signature = Signature::from_slice(signature).context("invalid signature length")?;
        ensure!(
            pins.iter().any(|pin| VerifyingKey::from_bytes(pin)
                .is_ok_and(|key| key.verify_strict(bytes, &signature).is_ok())),
            "untrusted runtime manifest"
        );
        // Serde also accepts positional arrays for structs. Require a named object.
        ensure!(
            bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
            "expected a runtime object"
        );
        let hashes: Manifest = serde_json::from_slice(bytes)?;
        ensure!(hashes.format == "laztty-split-v1", "unknown runtime format");
        ensure!(hashes.client != hashes.server, "ambiguous executable roles");
        let mut generation = Sha256::new_with_prefix(b"laztty-split-v1\0");
        // Fixed order, raw 32-byte digests; independent of JSON layout or signing key.
        for digest in [
            &hashes.client,
            &hashes.conpty,
            &hashes.console,
            &hashes.server,
        ] {
            ensure!(digest.len() == 64, "invalid SHA-256 length");
            let mut raw = [0; 32];
            HEXLOWER
                .decode_mut(digest.as_bytes(), &mut raw)
                .map_err(|_| anyhow::anyhow!("invalid SHA-256 digest"))?;
            generation.update(raw);
        }
        Ok(Self {
            hashes,
            generation: HEXLOWER.encode(&generation.finalize()),
        })
    }

    /// Lookup key for pipes and storage. Not proof of an executable's role.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Compare against the digest of the still-pinned executable.
    pub fn image(&self, role: Role) -> &str {
        match role {
            Role::Client => &self.hashes.client,
            Role::Server => &self.hashes.server,
        }
    }

    pub fn files(&self) -> [(&'static str, &str); 4] {
        [
            (Role::Client.filename(), self.image(Role::Client)),
            ("conpty.dll", &self.hashes.conpty),
            ("OpenConsole.exe", &self.hashes.console),
            (Role::Server.filename(), self.image(Role::Server)),
        ]
    }
}
