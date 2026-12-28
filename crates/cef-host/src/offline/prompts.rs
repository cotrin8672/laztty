//! Prevent Chromium UI, native file access, and permission grants. These
//! apply even if a user gesture initiated the request inside the page.
use super::Offline;
use cef::*;

impl Offline {
    pub fn permission_handler(&self) -> PermissionHandler {
        DenyPermissions::new()
    }

    pub fn download_handler(&self) -> DownloadHandler {
        DenyDownloads::new()
    }

    pub fn dialog_handler(&self) -> DialogHandler {
        DenyFiles::new()
    }

    pub fn jsdialog_handler(&self) -> JsdialogHandler {
        SuppressDialogs::new()
    }

    pub fn context_menu_handler(&self) -> ContextMenuHandler {
        NoMenu::new()
    }
}

wrap_permission_handler! {
    struct DenyPermissions;
    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _origin: Option<&CefString>, _permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cancel(); }
            1
        }

        fn on_show_permission_prompt(
            &self, _browser: Option<&mut Browser>, _id: u64,
            _origin: Option<&CefString>, _permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cont(PermissionRequestResult::DENY); }
            1
        }
    }
}

wrap_download_handler! {
    struct DenyDownloads;
    impl DownloadHandler {
        fn can_download(
            &self, _browser: Option<&mut Browser>, _url: Option<&CefString>,
            _method: Option<&CefString>,
        ) -> i32 { 0 }

        fn on_before_download(
            &self, _browser: Option<&mut Browser>, _item: Option<&mut DownloadItem>,
            _name: Option<&CefString>, _callback: Option<&mut BeforeDownloadCallback>,
        ) -> i32 {
            // Taking responsibility and dropping the callback cancels even
            // under Chrome style, where returning false permits default UI.
            1
        }

        fn on_download_updated(
            &self, _browser: Option<&mut Browser>, _item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            if let Some(callback) = callback { callback.cancel(); }
        }
    }
}

wrap_dialog_handler! {
    struct DenyFiles;
    impl DialogHandler {
        fn on_file_dialog(
            &self, _browser: Option<&mut Browser>, _mode: FileDialogMode,
            _title: Option<&CefString>, _path: Option<&CefString>,
            _filters: Option<&mut CefStringList>, _extensions: Option<&mut CefStringList>,
            _descriptions: Option<&mut CefStringList>, callback: Option<&mut FileDialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cancel(); }
            1
        }
    }
}

wrap_jsdialog_handler! {
    struct SuppressDialogs;
    impl JsdialogHandler {
        fn on_jsdialog(
            &self, _browser: Option<&mut Browser>, _origin: Option<&CefString>,
            _kind: JsdialogType, _message: Option<&CefString>, _default: Option<&CefString>,
            _callback: Option<&mut JsdialogCallback>, suppress: Option<&mut i32>,
        ) -> i32 {
            if let Some(suppress) = suppress { *suppress = 1; }
            0
        }

        fn on_before_unload_dialog(
            &self, _browser: Option<&mut Browser>, _message: Option<&CefString>,
            _reload: i32, callback: Option<&mut JsdialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback { callback.cont(1, None); }
            1
        }
    }
}

wrap_context_menu_handler! {
    struct NoMenu;
    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>, model: Option<&mut MenuModel>,
        ) {
            if let Some(model) = model { model.clear(); }
        }
    }
}
