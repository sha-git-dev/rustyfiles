use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_PublicDesktop, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnownFolder {
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
    Profile,
}

impl KnownFolder {
    pub const PINNED_DEFAULTS: [KnownFolder; 6] = [
        KnownFolder::Desktop,
        KnownFolder::Downloads,
        KnownFolder::Documents,
        KnownFolder::Pictures,
        KnownFolder::Music,
        KnownFolder::Videos,
    ];

    pub fn title(self) -> &'static str {
        match self {
            KnownFolder::Desktop => "Masaüstü",
            KnownFolder::Downloads => "İndirilenler",
            KnownFolder::Documents => "Belgeler",
            KnownFolder::Pictures => "Resimler",
            KnownFolder::Music => "Müzik",
            KnownFolder::Videos => "Videolar",
            KnownFolder::Profile => "Kullanıcı",
        }
    }

    /// The folder as Explorer's "This PC" lists it, a name the shell takes (`SHCreateItemFromParsingName`). Its picture is the
    /// folder's own (Desktop, Music...) wherever the folder is: the folder's path gives a plain folder once it is moved somewhere
    /// its desktop.ini did not follow (a sync folder such as Nextcloud or OneDrive leaves desktop.ini out), Explorer does not.
    pub fn this_pc_name(self) -> &'static str {
        match self {
            KnownFolder::Desktop => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}",
            KnownFolder::Downloads => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{088E3905-0323-4B02-9826-5D99428E115F}",
            KnownFolder::Documents => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{D3162B92-9365-467A-956B-92703ACA08AF}",
            KnownFolder::Pictures => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{24AD3AD4-A569-4530-98E1-AB02F9417AA8}",
            KnownFolder::Music => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{3DFDF296-DBEC-4FB4-81D1-6A3438BCF4DE}",
            KnownFolder::Videos => r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\::{F86FA3AB-70D2-4FC7-9C99-FCBF05467F3A}",
            // (the user's folder is no child of This PC: the desktop's own item)
            KnownFolder::Profile => r"::{59031A47-3F72-44A7-89C5-5595FE6B30EE}",
        }
    }

    fn id(self) -> GUID {
        match self {
            KnownFolder::Desktop => FOLDERID_Desktop,
            KnownFolder::Downloads => FOLDERID_Downloads,
            KnownFolder::Documents => FOLDERID_Documents,
            KnownFolder::Pictures => FOLDERID_Pictures,
            KnownFolder::Music => FOLDERID_Music,
            KnownFolder::Videos => FOLDERID_Videos,
            KnownFolder::Profile => FOLDERID_Profile,
        }
    }

    pub fn path(self) -> Option<PathBuf> {
        unsafe {
            let p = SHGetKnownFolderPath(&self.id(), KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.map(PathBuf::from)
        }
    }
}

pub fn known_folders() -> Vec<(KnownFolder, PathBuf)> {
    KnownFolder::PINNED_DEFAULTS
        .iter()
        .filter_map(|k| k.path().map(|p| (*k, p)))
        .collect()
}

/// The Public (all users) Desktop folder (`FOLDERID_PublicDesktop`, typically `C:\Users\Public\Desktop`).
pub fn public_desktop_path() -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_PublicDesktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolves_desktop() {
        let p = super::KnownFolder::Desktop.path().unwrap();
        assert!(p.exists());
    }

    #[test]
    fn the_shell_knows_every_this_pc_name() {
        use super::KnownFolder;
        use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
        use windows::core::HSTRING;
        crate::shell::ensure_com();
        for k in KnownFolder::PINNED_DEFAULTS.into_iter().chain([KnownFolder::Profile]) {
            let item: windows::core::Result<IShellItem> = unsafe { SHCreateItemFromParsingName(&HSTRING::from(k.this_pc_name()), None) };
            assert!(item.is_ok(), "{k:?}: {:?}", item.err());
        }
    }
}
