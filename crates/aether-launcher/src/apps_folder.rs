//! `shell:AppsFolder` enumeration (Win32 shortcuts + packaged apps) for the launcher's Apps page.
//!
//! `SHGetKnownFolderItem(FOLDERID_AppsFolder)` + `BHID_EnumItems` on a private STA worker. Every
//! item's parsing name launches through `shell:AppsFolder\<parsing name>`, so Store/MSIX apps and
//! Win32 apps share one [`AppRef::Aumid`] path.

use std::collections::HashMap;

use aether_types::{AppEntry, AppRef};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, ShellExecuteW, BHID_EnumItems,
    KF_FLAG_DEFAULT, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::indexer::{self, FrecencyRecord};

/// One `shell:AppsFolder` item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppsFolderItem {
    pub name: String,
    /// AUMID for packaged apps, a known-folder path or app id for Win32 apps.
    pub parsing_name: String,
}

impl AppsFolderItem {
    /// `shell:AppsFolder\<parsing name>`: what `ShellExecuteW` launches.
    pub fn shell_target(&self) -> String {
        shell_target(&self.parsing_name)
    }

    /// Packaged (Store / MSIX) apps have a `Family!App` parsing name.
    pub fn is_packaged(&self) -> bool {
        self.parsing_name.contains('!') && !self.parsing_name.contains(['\\', '/'])
    }
}

fn shell_target(id: &str) -> String {
    format!(r"shell:AppsFolder\{id}")
}

/// Every app in `shell:AppsFolder`, unsorted.
pub fn enumerate() -> Vec<AppEntry> {
    entries_with(enumerate_items(), &indexer::load_frecency_records())
}

/// Maps folder items to [`AppEntry`] with launch history from `frecency`.
pub fn entries_with(items: Vec<AppsFolderItem>, frecency: &HashMap<String, FrecencyRecord>) -> Vec<AppEntry> {
    items
        .into_iter()
        .map(|i| {
            let rec = frecency.get(&indexer::normalize(&i.name)).copied().unwrap_or_default();
            AppEntry {
                id: AppRef::Aumid(i.parsing_name.into_boxed_str()),
                name: i.name.into(),
                last_launch: rec.last_used,
                launches: rec.uses,
            }
        })
        .collect()
}

/// Raw `shell:AppsFolder` items (names + parsing names), noise filtered, on a worker STA.
pub fn enumerate_items() -> Vec<AppsFolderItem> {
    std::thread::Builder::new()
        .name("aether-appsfolder".into())
        .spawn(|| {
            // SAFETY: fresh thread; balanced with CoUninitialize when init succeeded.
            let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
            let out = enumerate_on_sta();
            if inited {
                // SAFETY: matches the successful init above.
                unsafe { CoUninitialize() };
            }
            out
        })
        .ok()
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
}

fn display(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: the returned string is freed with CoTaskMemFree.
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

fn enumerate_on_sta() -> Vec<AppsFolderItem> {
    let mut out = Vec::new();
    // SAFETY: COM objects live only on this STA thread.
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else {
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None::<&IBindCtx>, &BHID_EnumItems) else {
            return out;
        };
        loop {
            let mut batch: [Option<IShellItem>; 16] = Default::default();
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            for item in batch.iter().take(fetched as usize).flatten() {
                let (Some(name), Some(parsing_name)) = (display(item, SIGDN_NORMALDISPLAY), display(item, SIGDN_PARENTRELATIVEPARSING))
                else {
                    continue;
                };
                if keep(&name, &parsing_name) {
                    out.push(AppsFolderItem { name, parsing_name });
                }
            }
        }
    }
    out
}

/// Drops web links, docs and uninstallers that AppsFolder also lists.
fn keep(name: &str, parsing: &str) -> bool {
    let p = parsing.to_ascii_lowercase();
    if p.starts_with("http:") || p.starts_with("https:") || p.starts_with("mailto:") {
        return false;
    }
    if [".txt", ".pdf", ".htm", ".html", ".chm", ".url", ".rtf", ".md"].iter().any(|x| p.ends_with(x)) {
        return false;
    }
    let n = name.to_lowercase();
    !["uninstall", "readme", "read me", "release notes", "license", "website"].iter().any(|w| n.contains(w))
}

/// Launches `app` through the shell.
pub fn launch(app: &AppRef) -> Result<(), String> {
    let target = match app {
        AppRef::Aumid(id) if id.trim().is_empty() => return Err("This app can't be opened".into()),
        AppRef::Aumid(id) => shell_target(id.trim()),
        AppRef::Lnk(p) | AppRef::Exe(p) if p.as_os_str().is_empty() => return Err("This app can't be opened".into()),
        AppRef::Lnk(p) | AppRef::Exe(p) => p.to_string_lossy().into_owned(),
    };
    let file = HSTRING::from(target.as_str());
    let verb = if aether_types::opens_without_verb(&target) { PCWSTR::null() } else { w!("open") };
    // SAFETY: valid wide strings for the call's duration.
    let rc = unsafe { ShellExecuteW(None, verb, &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if rc.0 as usize > 32 {
        Ok(())
    } else {
        Err("Windows couldn't open this app".into())
    }
}

/// Most recently launched first (then most launched), the rest alphabetically, case-insensitive.
pub fn sort_for_menu(apps: &mut [AppEntry]) {
    apps.sort_by(|a, b| {
        b.last_launch
            .cmp(&a.last_launch)
            .then(b.launches.cmp(&a.launches))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, last: Option<u64>, n: u32) -> AppEntry {
        AppEntry { id: AppRef::Exe(format!("{name}.exe").into()), name: name.into(), last_launch: last, launches: n }
    }

    #[test]
    fn recent_first_then_alphabetical() {
        let mut v = vec![app("zed", None, 0), app("Alpha", None, 0), app("term", Some(5), 1), app("obs", Some(9), 1)];
        sort_for_menu(&mut v);
        let names: Vec<&str> = v.iter().map(|a| &*a.name).collect();
        assert_eq!(names, ["obs", "term", "Alpha", "zed"]);
        assert!(launch(&AppRef::Exe("".into())).is_err());
        assert!(launch(&AppRef::Aumid(" ".into())).is_err());
    }

    #[test]
    fn items_map_to_aumid_entries_with_history() {
        let calc = AppsFolderItem {
            name: "Calculator".into(),
            parsing_name: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
        };
        assert!(calc.is_packaged());
        assert_eq!(calc.shell_target(), r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        let win32 = AppsFolderItem { name: "Paint".into(), parsing_name: r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\mspaint.exe".into() };
        assert!(!win32.is_packaged());
        let mut f = HashMap::new();
        f.insert("calculator".to_string(), FrecencyRecord { uses: 3, last_used: Some(77) });
        let e = entries_with(vec![calc, win32], &f);
        assert_eq!(e[0].id, AppRef::Aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!((e[0].launches, e[0].last_launch), (3, Some(77)));
        assert_eq!((e[1].launches, e[1].last_launch), (0, None));
    }

    #[test]
    fn noise_is_filtered() {
        assert!(keep("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!keep("Docs", "https://example.com"));
        assert!(!keep("Uninstall Foo", r"C:\Foo\unins000.exe"));
        assert!(!keep("Readme", r"C:\Foo\README.txt"));
    }

    #[test]
    fn live_enumeration_is_well_formed() {
        for i in enumerate_items() {
            assert!(!i.name.is_empty() && !i.parsing_name.is_empty());
        }
    }
}
