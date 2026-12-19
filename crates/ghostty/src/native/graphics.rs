use super::NativeTerminal;
use anyhow::Result;
pub use laztty_terminal_api::KittyGraphicsOptions;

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
