use super::NativeTerminal;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct KittyGraphicsOptions {
    pub image_storage_mib: u16,
    pub allow_local_media: bool,
}

impl Default for KittyGraphicsOptions {
    fn default() -> Self {
        Self {
            image_storage_mib: 64,
            allow_local_media: false,
        }
    }
}

impl KittyGraphicsOptions {
    pub fn validate(self) -> Result<()> {
        ensure!(
            (1..=256).contains(&self.image_storage_mib),
            "kitty_graphics.image_storage_mib must be between 1 and 256"
        );
        Ok(())
    }

    pub fn for_local_pty(mut self, local: bool) -> Self {
        self.allow_local_media &= local;
        self
    }
}

impl NativeTerminal {
    pub fn set_kitty_graphics_options(&mut self, options: KittyGraphicsOptions) -> Result<()> {
        options.validate()?;
        let storage_bytes = u64::from(options.image_storage_mib) << 20;
        let temp = options.allow_local_media.then(std::env::temp_dir);
        self.inner
            .set_kitty_image_storage_limit(Some(storage_bytes))?
            .set_kitty_image_from_file_allowed(options.allow_local_media)?
            .set_kitty_image_from_shared_mem_allowed(options.allow_local_media)?
            .set_kitty_image_temp_file_dir(temp.as_deref())?;
        Ok(())
    }
}
