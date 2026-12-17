//! What the middle island shows and what a click on it does. Pure: the pinned apps, the running windows and the foreground window
//! are arguments, so the merge, its order and the click decisions are tested without a window.

use std::path::{Path, PathBuf};

use crate::tasklist::{BrowserProfile, Relaunch, Task, browser_profile_from_args, browser_profile_from_key, profiles_compatible};

/// How to start an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Open this shortcut (`.lnk`) like Explorer does: its arguments, working directory and "run as" come along.
    Link(PathBuf),
    /// Start this program.
    Exe { path: PathBuf, args: String },
    /// A packaged (Store) app by its AppUserModelID.
    Packaged(String),
}

impl Launch {
    /// The file on disk this app is started from: the shortcut or the program. `None` for a packaged app, which has no file of its
    /// own to show, to give properties for or to start as administrator.
    pub fn file(&self) -> Option<&std::path::Path> {
        match self {
            Launch::Link(p) | Launch::Exe { path: p, .. } => Some(p),
            Launch::Packaged(_) => None,
        }
    }
}

/// Where an app's icon comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSource {
    /// A program, a document or a folder on disk: the shell's own icon for it.
    File(PathBuf),
    /// An icon stored in a file (a shortcut's own icon location).
    Resource { file: PathBuf, index: i32 },
    /// A packaged app by its AppUserModelID (`shell:AppsFolder`).
    Packaged(String),
    /// A shell place by its parsing name (`shell:RecycleBinFolder`).
    Shell(String),
    /// The icon a running window has set itself (a program with no file the shell can ask).
    Window(isize),
}

/// An app pinned to the Windows taskbar (read from the taskbar's own pin folder, never written).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedApp {
    /// The shortcut's name without `.lnk`, or the packaged app's display name.
    pub name: String,
    /// What a running window is matched against (see [`pin_matches`]): the AppUserModelID, lower case, when the pin has one.
    pub aumid: Option<String>,
    /// The program the pin starts, lower case, when it has one that exists.
    pub exe: Option<String>,
    pub launch: Launch,
    pub icon: IconSource,
}

/// A place the dock links to after the apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    RecycleBin,
    Downloads,
    TaskManager,
}

/// The Recycle Bin's picture for a state the caller knows (issue 887): the icon Windows keeps for "full" or "empty" under the bin's
/// class (`DefaultIcon`, the user's own choice first), as a resource of its file. The shell's `shell:RecycleBinFolder` picture comes
/// from its icon cache, which can still hold the old state for a while after the bin changed (the dock asked a second after a file
/// was restored from the bin and got the full bin, and kept it). `None` when the registry names no picture: the shell's then.
pub fn recycle_bin_icon(full: bool) -> Option<IconSource> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    const CLSID: &str = "{645FF040-5081-101B-9F08-00AA002F954E}";
    let value = if full { "full" } else { "empty" };
    let user = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{CLSID}\DefaultIcon");
    let machine = format!(r"CLSID\{CLSID}\DefaultIcon");
    let text = crate::bench::reg_string(HKEY_CURRENT_USER, &user, value).or_else(|| crate::bench::reg_string(HKEY_CLASSES_ROOT, &machine, value))?;
    // (`reg_string` can hand back what follows the value's end too: an expanded value is shorter than the size Windows reports)
    let text = text.split(char::from(0)).next().unwrap_or_default();
    let (file, index) = crate::tasklist::icon_resource(&crate::localized::expand_env(text))?;
    Some(IconSource::Resource { file, index })
}

impl Place {
    /// The shell parsing name the icon is asked with.
    pub fn icon_source(self) -> IconSource {
        match self {
            Place::RecycleBin => IconSource::Shell("shell:RecycleBinFolder".into()),
            Place::Downloads => match crate::known::KnownFolder::Downloads.path() {
                Some(p) => IconSource::File(p),
                None => IconSource::Shell("shell:Downloads".into()),
            },
            Place::TaskManager => IconSource::File(super::taskmgr::system_dir().join(super::taskmgr::PROGRAM)),
        }
    }

    /// The argument rustyfiles opens the place with (the same strings its command line takes): the Recycle Bin's shell name, the
    /// Downloads folder's path.
    pub fn open_argument(self) -> String {
        match self {
            Place::RecycleBin => "shell:RecycleBinFolder".into(),
            Place::Downloads => crate::known::KnownFolder::Downloads.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "shell:Downloads".into()),
            Place::TaskManager => "taskmgr".into(),
        }
    }
}

/// One app in the dock, pinned or only running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockApp {
    /// A stable identity (lower case): the AppUserModelID, else the program path, else the window's process.
    pub key: String,
    pub name: String,
    pub pinned: bool,
    /// How to start it; `None` for a running program that cannot be started again (no known program).
    pub launch: Option<Launch>,
    pub icon: IconSource,
    /// Its task windows, the one used last first (the order [`crate::tasklist::tasks`] gives).
    pub windows: Vec<isize>,
    /// The foreground window is one of them and is not minimized.
    pub active: bool,
}

impl DockApp {
    pub fn running(&self) -> bool {
        !self.windows.is_empty()
    }

    /// Everything its icon can come from, best first: the icon the app was given, then the icon one of its task windows has set itself
    /// (a few windows are tried: the first may be a splash screen with none), then, for a packaged app, the logo of its package. The
    /// dock asks for them in turn and draws a letter only when none gives a picture.
    pub fn icon_chain(&self) -> Vec<IconSource> {
        let mut chain = vec![self.icon.clone()];
        // the same package under another letter case (the key is lower case) is the same logo
        let same = |a: &IconSource, b: &IconSource| match (a, b) {
            (IconSource::Packaged(x), IconSource::Packaged(y)) => x.eq_ignore_ascii_case(y),
            _ => a == b,
        };
        let mut add = |s: IconSource| {
            if !chain.iter().any(|c| same(c, &s)) {
                chain.push(s);
            }
        };
        for &w in self.windows.iter().take(3) {
            add(IconSource::Window(w));
        }
        // (not when the app was given a picture of its own: the package logo is ranked first and would replace it, issue 785)
        let chosen_picture = matches!(&self.icon, IconSource::File(p) if super::iconload::is_picture_file(p));
        if looks_packaged(&self.key) && !chosen_picture {
            add(IconSource::Packaged(self.key.clone()));
        }
        chain
    }
}

/// An item of the middle island, left to right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockItem {
    App(DockApp),
    /// The thin line between the apps and the places.
    Separator,
    Place(Place),
}

/// What a click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickAction {
    /// Not running: start it.
    Start,
    /// Running but not in front: bring this window (its last used one) to the front, restoring it if minimised.
    Raise(isize),
    /// In front: minimise this window.
    Minimize(isize),
}

/// The decision for a click on an app whose task windows are `windows` (last used first) while `foreground` is in front.
/// `foreground_minimized` is whether that window is minimised: a minimised window can still be the foreground one, so being in front
/// alone does not make a click a minimise. (Measured on WPS Office: its document window stays the foreground window after another
/// process minimises it - its home window gives the foreground up. A second minimise was a no-op, so the app could not be restored
/// by clicking its icon again.)
pub fn click_action(windows: &[isize], foreground: isize, foreground_minimized: bool) -> ClickAction {
    match windows.first() {
        None => ClickAction::Start,
        Some(&first) => {
            if windows.contains(&foreground) && !foreground_minimized {
                ClickAction::Minimize(foreground)
            } else if windows.contains(&foreground) {
                // a minimised window that is still in front: the click restores it, as Windows' own taskbar does
                ClickAction::Raise(foreground)
            } else {
                ClickAction::Raise(first)
            }
        }
    }
}

/// A middle click: another instance, whether or not one is running.
pub fn middle_click_action() -> ClickAction {
    ClickAction::Start
}

/// Whether a pinned app is the same app as a running group. `group` is [`Task::group`] (lower case AppUserModelID, else the
/// program path; the windows of a packaged app are given their process's package id first, see [`super::identity`]), `tasks` the
/// group's windows. They match when the identities agree, or - a pin with no AppUserModelID of its own, or
/// a window that sets another one than its shortcut carries (a program that names itself at run time) - when the program is the
/// same.
/// The publisher id of Microsoft's own Store packages (`Microsoft.WindowsNotepad_8wekyb3d8bbwe`).
const MICROSOFT_PUBLISHER: &str = "8wekyb3d8bbwe";

/// Browser profile explicitly named by a pin (from its launch arguments and/or its AppUserModelID).
pub(crate) fn pin_profile(pin: &PinnedApp) -> Option<BrowserProfile> {
    let from_args = match &pin.launch {
        Launch::Exe { args, .. } => browser_profile_from_args(args),
        _ => None,
    };
    let from_id = pin.aumid.as_deref().and_then(browser_profile_from_key);
    match (from_args, from_id) {
        (Some(a), b) => Some(a.merge_fallback(b)),
        (None, b) => b,
    }
}

/// Browser profile of a running window group (from its windows' relaunch arguments and/or its group key).
fn group_profile(group: &str, tasks: &[Task]) -> Option<BrowserProfile> {
    let from_args = tasks.iter().find_map(|t| t.relaunch.as_ref().and_then(|r| browser_profile_from_args(&r.args)));
    let from_id = browser_profile_from_key(group).or_else(|| tasks.iter().find_map(|t| t.app_id.as_deref().and_then(browser_profile_from_key)));
    match (from_args, from_id) {
        (Some(a), b) => Some(a.merge_fallback(b)),
        (None, b) => b,
    }
}

/// Stable identity key for a pinned app that is not running.
/// Includes browser profile / launch arguments when the pin has no explicit AppUserModelID so two pins
/// targeting the same browser executable (e.g. Chrome `Default` and `Profile 28`) never share a key.
fn idle_key(pin: &PinnedApp) -> String {
    if let Some(aumid) = &pin.aumid {
        return aumid.clone();
    }
    let base = pin.exe.clone().unwrap_or_else(|| pin.name.to_lowercase());
    if let Launch::Exe { args, .. } = &pin.launch {
        if let Some(tag) = browser_profile_from_args(args).and_then(|p| p.idle_tag()) {
            return format!("{base}#profile={tag}");
        }
        let trimmed = args.trim();
        if !trimmed.is_empty() {
            return format!("{base}#args={}", trimmed.to_lowercase());
        }
    }
    base
}

/// Whether `pin` is a high-specificity match for `(group, tasks)`: exact AppUserModelID match,
/// or a matching program where both pin and group explicitly name the same browser profile.
fn pin_matches_specific(pin: &PinnedApp, group: &str, tasks: &[Task]) -> bool {
    if let Some(id) = &pin.aumid
        && id == group
    {
        return true;
    }
    pin_profile(pin).is_some() && group_profile(group, tasks).is_some() && pin_matches(pin, group, tasks)
}

pub fn pin_matches(pin: &PinnedApp, group: &str, tasks: &[Task]) -> bool {
    if let Some(id) = &pin.aumid
        && id == group
    {
        return true;
    }
    // A browser's installed site (a Chrome, Edge or Brave web app) is an app of its own, run by the browser's program: its windows are
    // not the browser's, and the browser's windows are not its. Only its own id matches it (issue 150: a web app's window went to the
    // browser's pin, and a closed web app's pin took the browser's windows).
    // The same package under another app id is the same app still (issue 2524: ChatGPT's pinned shortcut and its running window name
    // two entries of one package, so by id alone the window stood beside the pin as a second icon, with no running mark on the pin).
    // A package renamed by its publisher keeps the publisher's 13 characters under the new name (`OpenAI.ChatGPT_...!ChatGPT` pinned,
    // `OpenAI.Codex_...!App` running): the same publisher on the same program is the same app. Another publisher on that program is not
    // (issue 2391: a Store app hosted by Edge took the Edge pin through the shared program, so the program alone never joins them).
    // A browser's installed site stays strict in the same way (issue 150): only its own id matches it.
    let pin_publisher = pin.aumid.as_deref().and_then(|id| id.split_once('!').and_then(|(family, _)| family.rsplit_once('_').map(|(_, pubid)| pubid)));
    let group_publisher = group.split_once('!').and_then(|(family, _)| family.rsplit_once('_').map(|(_, pubid)| pubid));
    // Not for Microsoft's own publisher id: its first-party apps are many apps under one publisher and some share a program (the
    // new Sticky Notes runs in OneNote's), so OneNote's window took a Sticky Notes pin and showed its picture (issue 2522).
    let same_publisher = pin_publisher.is_some() && pin_publisher == group_publisher
        && pin_publisher != Some(MICROSOFT_PUBLISHER)
        && pin.aumid.as_deref().is_some_and(looks_packaged)
        && looks_packaged(group);
    if same_publisher && pin.exe.is_some() && pin.exe.as_deref() == tasks.first().and_then(|t| t.exe.as_deref()).map(|p| p.to_string_lossy().to_lowercase()).as_deref() {
        return true;
    }
    // Firefox gives a taskbar tab window a plain UUID as its id (issue 2687: that window matched the Firefox pin by program alone and
    // the site picture stood on the Firefox pin). A UUID id on a Firefox window or a Firefox pin is a site of its own in the same way.
    let firefox = pin.exe.as_deref().is_some_and(|exe| exe.ends_with("\\firefox.exe") || exe.ends_with("/firefox.exe"))
        || tasks.iter().any(|t| t.exe.as_deref().and_then(|exe| exe.file_name()).is_some_and(|name| name.eq_ignore_ascii_case("firefox.exe")));
    let firefox_site = firefox && (is_uuid(group) || pin.aumid.as_deref().is_some_and(is_uuid));
    if firefox_site
        || is_web_app(group)
        || (looks_packaged(group) && !same_publisher)
        || pin.aumid.as_deref().is_some_and(|id| is_web_app(id) || (looks_packaged(id) && !same_publisher))
    {
        return false;
    }
    // Distinct browser profiles (e.g. Chrome `Default` vs `Profile 28`) share the same executable but are separate identities:
    // never let one profile's pin steal another profile's windows via the executable fallback.
    if !profiles_compatible(pin_profile(pin).as_ref(), group_profile(group, tasks).as_ref()) {
        return false;
    }
    if let Some(exe) = &pin.exe {
        if exe == group {
            return true;
        }
        // (the program of the window, or the one the window names to be started again: Steam's window is its helper's, the pin is
        // steam.exe)
        let same = |p: &std::path::Path| p.to_string_lossy().to_lowercase() == *exe;
        return tasks.iter().any(|t| t.exe.as_deref().is_some_and(same) || t.relaunch.as_ref().is_some_and(|r| same(&r.program)));
    }
    false
}

/// Whether an AppUserModelID (lower case) is a browser site window: a Chromium site id with `._crx_` in it or a packaged Firefox
/// taskbar tab id with `:taskbartab` in it.
pub fn is_web_app(aumid: &str) -> bool {
    aumid.contains("._crx_") || aumid.contains(":taskbartab")
}

/// Whether the text is a UUID in its plain hyphenated form.
fn is_uuid(text: &str) -> bool {
    let mut parts = text.split('-');
    [8, 4, 4, 4, 12].into_iter().all(|len| parts.next().is_some_and(|part| part.len() == len && part.bytes().all(|byte| byte.is_ascii_hexdigit()))) && parts.next().is_none()
}

/// The AppUserModelID of a packaged app looks like `Package.Name_publisherid!AppId`.
pub fn looks_packaged(aumid: &str) -> bool {
    let Some((family, app)) = aumid.split_once('!') else { return false };
    !app.is_empty() && family.contains('_') && !aumid.contains(char::is_whitespace) && !aumid.contains(['\\', '/', ':'])
}

/// What an app's jump list (and its names) are looked up by: its AppUserModelID when it has one that a jump-list file is named by
/// (the launch is a packaged app, or the key looks like one), and its program when it has one on disk (the launch, else an icon that
/// is a `.exe`). The app menu and the probe that measures it both read this, so a count taken by the probe is the menu's.
pub fn jump_identity(app: &DockApp) -> (Option<String>, Option<PathBuf>) {
    let aumid = match &app.launch {
        Some(Launch::Packaged(id)) => Some(id.clone()),
        _ if looks_packaged(&app.key) => Some(app.key.clone()),
        _ => None,
    };
    let exe = match &app.launch {
        Some(Launch::Exe { path, .. }) => Some(path.clone()),
        _ => match &app.icon {
            IconSource::File(p) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) => Some(p.clone()),
            _ => None,
        },
    };
    (aumid, exe)
}

/// A name for a running app that has no pin to take it from: the program's file name, else the first window's title.
pub fn fallback_name(tasks: &[Task]) -> String {
    if let Some(name) = tasks.iter().find_map(|t| t.relaunch.as_ref().and_then(|r| r.name.clone())) {
        return name;
    }
    let t = tasks.first();
    // (the program the window names to be started again before the window's own: "Steam", not "Steamwebhelper")
    let program = tasks.iter().find_map(|t| t.relaunch.as_ref().map(|r| &r.program)).or_else(|| t.and_then(|t| t.exe.as_ref()));
    if let Some(stem) = program.and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()) {
        let mut c = stem.chars();
        return match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => stem,
        };
    }
    if let Some(t) = t {
        if !t.title.is_empty() {
            return t.title.clone();
        }
        if let Some(id) = &t.app_id {
            return id.clone();
        }
    }
    String::new()
}

/// The AppUserModelID of the Control Panel's window (Explorer's process shows it).
const CONTROL_PANEL_ID: &str = "microsoft.windows.controlpanel";

/// Whether a running group is an app that Explorer's own process shows under an id of its own (the Control Panel), not a folder
/// window: its program is explorer.exe, so the program's icon and name would be File Explorer's.
fn shown_by_explorer(group: &str, first: &Task) -> bool {
    let explorer = first.exe.as_deref().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"));
    explorer && first.app_id.is_some() && group != "microsoft.windows.explorer"
}

/// The icon of a running app whose window names a program to start again: that program, unless its file has no icon of its own -
/// the shell then draws its generic document picture, so the window's own program is used instead (issue 436).
fn relaunch_icon(r: &Relaunch, exe: Option<&PathBuf>, has_icon: impl FnOnce(&Path) -> bool) -> IconSource {
    // the icon the window asks for comes first: a browser's installed web app is the browser's program with its own icon (issue 689)
    if let Some((file, index)) = &r.icon {
        return IconSource::Resource { file: file.clone(), index: *index };
    }
    let path = if has_icon(&r.program) || exe.is_none() { &r.program } else { exe.unwrap() };
    IconSource::File(path.clone())
}

/// The app for a running group, with the reading of a program's resource directory given, so the icon choice is tested without the disk.
fn running_app_with(group: &str, tasks: &[Task], foreground: isize, has_icon: impl Fn(&Path) -> bool, knows_id: &dyn Fn(&str) -> bool) -> DockApp {
    let first = &tasks[0];
    // (a minimized window is not the active one: Show Desktop minimizes without giving another window the foreground, and the
    // foreground stayed on it, so the wide mark stayed under an app that was not on the screen)
    let active = foreground != 0 && tasks.iter().any(|t| t.hwnd == foreground && !t.minimized);
    let windows: Vec<isize> = tasks.iter().map(|t| t.hwnd).collect();
    if shown_by_explorer(group, first) {
        // (the Control Panel showed with File Explorer's icon and name; Windows' taskbar gives it its own)
        let control_panel = group == CONTROL_PANEL_ID;
        let icon = if control_panel { IconSource::Shell("shell:ControlPanelFolder".into()) } else { IconSource::Window(first.hwnd) };
        let launch = control_panel.then(|| Launch::Exe { path: first.exe.clone().unwrap_or_default(), args: "shell:ControlPanelFolder".into() });
        let name = if first.title.is_empty() { fallback_name(tasks) } else { first.title.clone() };
        return DockApp { key: group.to_string(), name, pinned: false, launch, icon, active, windows };
    }
    // what the window asks to be started again with comes before its own program (see `tasklist::Relaunch`)
    let again = tasks
        .iter()
        .find_map(|t| t.relaunch.as_ref().filter(|r| r.icon.is_some()))
        .or_else(|| tasks.iter().find_map(|t| t.relaunch.as_ref()));
    // A browser's installed site whose window names nothing to start (a Chrome app window sets only its AppUserModelID) is known by
    // that id, as a packaged app is: the shell's apps folder has it from the app's Start menu shortcut, with its icon and its start.
    // By its program it was the browser, with the browser's icon, and a pin made from it started the browser.
    // Only when the shell does know the id (`knows_id`): with the site's shortcut removed the id names nothing, and a pin made from it
    // had no icon and started nothing; the browser's program is the better answer then.
    let by_id = first.app_id.as_deref().filter(|id| looks_packaged(id) || (again.is_none() && is_web_app(&id.to_lowercase()) && knows_id(id)));
    let launch = match (by_id, again, &first.exe) {
        (Some(id), _, _) => Some(Launch::Packaged(id.to_string())),
        (None, Some(r), _) => Some(Launch::Exe { path: r.program.clone(), args: r.args.clone() }),
        (None, None, Some(exe)) => Some(Launch::Exe { path: exe.clone(), args: String::new() }),
        (None, None, None) => None,
    };
    let icon = match (by_id, again, &first.exe) {
        (Some(id), _, _) => IconSource::Packaged(id.to_string()),
        (None, Some(r), _) => relaunch_icon(r, first.exe.as_ref(), has_icon),
        (None, None, Some(exe)) => IconSource::File(exe.clone()),
        (None, None, None) => IconSource::Window(first.hwnd),
    };
    DockApp { key: group.to_string(), name: fallback_name(tasks), pinned: false, launch, icon, active, windows }
}

/// The middle island's items: the pinned apps in their given order (each with its windows when it is running), then the running apps
/// that are not pinned in the order of `groups` (the order the windows first appeared in), then a separator, then the Recycle Bin
/// and the Downloads folder. A group is taken by the first pin that matches it and by no other.
pub fn merge(pins: &[PinnedApp], groups: Vec<(String, Vec<Task>)>, foreground: isize) -> Vec<DockItem> {
    let mut items = merge_with(pins, groups, foreground, super::iconload::has_own_icon_cached, &apps_folder_knows);
    use_start_menu_icons(&mut items, super::linkicon::start_menu_icon);
    items
}

fn use_start_menu_icons(items: &mut [DockItem], start_menu_icon: impl Fn(&Path) -> Option<IconSource>) {
    for item in items {
        let DockItem::App(app) = item else { continue };
        let IconSource::File(program) = &app.icon else { continue };
        if let Some(icon) = start_menu_icon(program) {
            app.icon = icon;
        }
    }
}

/// `merge` with the choice of which program files have an icon of their own injected (issue 436: a pin can name a launcher stub
/// whose shell picture is the generic document icon while its running window knows the real program).
/// Whether the shell's apps folder has an app with this AppUserModelID (an installed site's Start menu shortcut gives it one). The
/// island is built on the interface thread, so the shell is never waited for here: an id not asked about yet counts as known (the
/// usual case, the site's shortcut is there) while a thread of its own asks the shell, and the answer, kept for five minutes, is
/// used from the next listing on.
fn apps_folder_knows(id: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static SEEN: Mutex<Option<HashMap<String, (Option<bool>, Instant)>>> = Mutex::new(None);
    const KEEP: Duration = Duration::from_secs(300);
    let Ok(mut m) = SEEN.lock() else { return true };
    let m = m.get_or_insert_with(HashMap::new);
    if let Some((known, at)) = m.get(id) && at.elapsed() < KEEP {
        return known.unwrap_or(true);
    }
    let last = m.get(id).and_then(|(k, _)| *k).unwrap_or(true);
    m.insert(id.to_string(), (m.get(id).and_then(|(k, _)| *k), Instant::now()));
    let id = id.to_string();
    std::thread::spawn(move || {
        let known = super::pins::packaged_name(&id).is_some();
        if let Ok(mut m) = SEEN.lock() {
            m.get_or_insert_with(HashMap::new).insert(id, (Some(known), Instant::now()));
        }
    });
    last
}

fn merge_with(pins: &[PinnedApp], groups: Vec<(String, Vec<Task>)>, foreground: isize, has_icon: impl Fn(&Path) -> bool, knows_id: &dyn Fn(&str) -> bool) -> Vec<DockItem> {
    let mut groups: Vec<Option<(String, Vec<Task>)>> = groups.into_iter().filter(|(_, t)| !t.is_empty()).map(Some).collect();
    let mut matched: Vec<Option<(String, Vec<Task>)>> = vec![None; pins.len()];
    // Pass 1: exact AppUserModelID and explicit browser-profile matches claim their groups first so
    // a generic executable pin earlier in the list cannot steal a more specific pin's windows.
    for (pi, pin) in pins.iter().enumerate() {
        if let Some(gi) = groups.iter().position(|g| g.as_ref().is_some_and(|(k, t)| pin_matches_specific(pin, k, t))) {
            matched[pi] = groups[gi].take();
        }
    }
    // Pass 2: general matches (executable fallback, same-publisher package, etc.).
    for (pi, pin) in pins.iter().enumerate() {
        if matched[pi].is_some() {
            continue;
        }
        if let Some(gi) = groups.iter().position(|g| g.as_ref().is_some_and(|(k, t)| pin_matches(pin, k, t))) {
            matched[pi] = groups[gi].take();
        }
    }
    let mut items = Vec::new();
    for (pin, hit) in pins.iter().zip(matched) {
        let (key, windows, active, running_icon) = match hit {
            Some((k, t)) => {
                if t.is_empty() {
                    (k, Vec::new(), false, None)
                } else {
                    let app = running_app_with(&k, &t, foreground, &has_icon, knows_id);
                    (k, app.windows, app.active, Some(app.icon))
                }
            }
            None => (idle_key(pin), Vec::new(), false, None),
        };
        // A pin's own icon still wins when it is a real icon (a shortcut's icon location, a program with resources). Only a file
        // without any icon of its own - the shell then hands out its generic document picture - yields to the running app's icon.
        let icon = match (&pin.icon, running_icon) {
            (IconSource::File(p), Some(better)) if !has_icon(p) => better,
            _ => pin.icon.clone(),
        };
        items.push(DockItem::App(DockApp {
            key,
            name: pin.name.clone(),
            pinned: true,
            launch: Some(pin.launch.clone()),
            icon,
            active,
            windows,
        }));
    }
    for (k, t) in groups.into_iter().flatten() {
        items.push(DockItem::App(running_app_with(&k, &t, foreground, &has_icon, knows_id)));
    }
    items.push(DockItem::Separator);
    items.push(DockItem::Place(Place::RecycleBin));
    items.push(DockItem::Place(Place::Downloads));
    drop_lone_separator(&mut items);
    items
}

/// Which of the middle island's places are hidden (`Settings::dock_hide_recycle_bin`, `Settings::dock_hide_downloads`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HiddenPlaces {
    pub recycle_bin: bool,
    pub downloads: bool,
}

impl HiddenPlaces {
    pub const NONE: Self = Self { recycle_bin: false, downloads: false };
    pub const ALL: Self = Self { recycle_bin: true, downloads: true };

    pub fn hides(self, place: Place) -> bool {
        match place {
            Place::RecycleBin => self.recycle_bin,
            Place::Downloads => self.downloads,
            // (Task Manager is gated only by its own switch, see `shape`.)
            Place::TaskManager => false,
        }
    }
}

/// The middle island's items as the user wants them (a Discord request, 2026-11-28): the Recycle Bin and/or Downloads left out
/// (`hidden_places`), Task Manager added at the end (`show_task_manager`, gated only by its own switch, never by
/// `hidden_places`), the apps named in `ignored` left out ("chrome.exe, Spotify": a program's file name or the app's name, any case,
/// separated by commas or semicolons), and a line between the pinned apps and the running ones that are not pinned (`divider`). Pure.
pub fn shape(items: Vec<DockItem>, hidden_places: HiddenPlaces, ignored: &str, divider: bool, show_task_manager: bool) -> Vec<DockItem> {
    let ignored: Vec<String> = ignored.split([',', ';']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    let is_ignored = |a: &DockApp| {
        let file = match &a.launch {
            Some(Launch::Exe { path, .. }) => path.file_name().map(|n| n.to_string_lossy().to_lowercase()),
            Some(Launch::Link(path)) => path.file_stem().map(|n| n.to_string_lossy().to_lowercase()),
            _ => None,
        };
        let name = a.name.to_lowercase();
        ignored.iter().any(|i| {
            // (a Store app has no program file to match: "spotify.exe" is matched by its name too)
            *i == name
                || i.strip_suffix(".exe") == Some(name.as_str())
                || file.as_deref().is_some_and(|f| f == i || f.strip_suffix(".exe") == Some(i.as_str()))
                || a.key.ends_with(&format!("\\{i}"))
                || a.key.ends_with(&format!("\\{i}.exe"))
        })
    };
    let mut out: Vec<DockItem> = items
        .into_iter()
        .filter(|i| match i {
            DockItem::Place(p) => !hidden_places.hides(*p),
            DockItem::App(a) => !is_ignored(a),
            DockItem::Separator => true,
        })
        .collect();
    if !out.iter().any(|i| matches!(i, DockItem::Place(_))) {
        // (the line before the places separates nothing now)
        while matches!(out.last(), Some(DockItem::Separator)) {
            out.pop();
        }
    }
    if show_task_manager && !out.iter().any(|i| matches!(i, DockItem::Place(Place::TaskManager))) {
        if !out.is_empty() && !out.iter().any(|i| matches!(i, DockItem::Place(_))) && !matches!(out.last(), Some(DockItem::Separator)) {
            out.push(DockItem::Separator);
        }
        out.push(DockItem::Place(Place::TaskManager));
    }
    drop_lone_separator(&mut out);
    if divider {
        let last_pinned = out.iter().rposition(|i| matches!(i, DockItem::App(a) if a.pinned));
        let first_running = out.iter().position(|i| matches!(i, DockItem::App(a) if !a.pinned));
        if let (Some(lp), Some(fr)) = (last_pinned, first_running)
            && fr == lp + 1
        {
            out.insert(fr, DockItem::Separator);
        }
    }
    out
}

/// The separator stands between the apps and the places: with no app before it, it separates nothing and goes (issue 160).
pub fn drop_lone_separator(items: &mut Vec<DockItem>) {
    if !items.iter().any(|i| matches!(i, DockItem::App(_))) {
        items.retain(|i| !matches!(i, DockItem::Separator));
    }
}

/// Puts the running groups in the order they were FIRST SEEN in, whatever order they come in now. The task list comes in Z order
/// (the active window first), so without this every click on a running app that is not pinned moved it to the front of the
/// running ones and its neighbours shifted. `seen` is the
/// island's memory: a group that is gone leaves it (and takes the end if it comes back, as on the taskbar), a new one joins at the
/// end, several new ones in the order given.
pub fn keep_order(seen: &mut Vec<String>, groups: Vec<(String, Vec<Task>)>) -> Vec<(String, Vec<Task>)> {
    seen.retain(|k| groups.iter().any(|(g, t)| g == k && !t.is_empty()));
    for (k, t) in &groups {
        if !t.is_empty() && !seen.contains(k) {
            seen.push(k.clone());
        }
    }
    let place = |k: &str| seen.iter().position(|s| s == k).unwrap_or(usize::MAX);
    let mut groups = groups;
    // (stable: groups with no window keep their place among themselves at the end; `merge` drops them)
    groups.sort_by_key(|(k, _)| place(k));
    groups
}

/// The `hover` slots of an item list: one per item, icons for apps and places, a separator for the line.
pub fn slots(items: &[DockItem]) -> Vec<super::hover::Slot> {
    items.iter().map(|i| if matches!(i, DockItem::Separator) { super::hover::Slot::Separator } else { super::hover::Slot::Icon }).collect()
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    fn app(name: &str, exe: &str, pinned: bool) -> DockItem {
        DockItem::App(DockApp {
            key: format!("c:\\apps\\{exe}"),
            name: name.into(),
            pinned,
            launch: Some(Launch::Exe { path: PathBuf::from(format!("C:\\Apps\\{exe}")), args: String::new() }),
            icon: IconSource::Window(0),
            windows: Vec::new(),
            active: false,
        })
    }

    fn names(items: &[DockItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                DockItem::App(a) => a.name.clone(),
                DockItem::Separator => "|".into(),
                DockItem::Place(p) => format!("{p:?}"),
            })
            .collect()
    }

    #[test]
    fn the_middle_island_follows_the_users_choices() {
        let items = || vec![app("Code", "code.exe", true), app("Chrome", "chrome.exe", false), app("Spotify", "spotify.exe", false), DockItem::Separator, DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads)];
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "", false, false)), names(&items()), "nothing asked: as it was");
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "", false, true)), ["Code", "Chrome", "Spotify", "|", "RecycleBin", "Downloads", "TaskManager"], "with Task Manager at the end");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "", false, true)), ["Code", "Chrome", "Spotify", "|", "TaskManager"], "Task Manager stays when both places are hidden, with its line");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "", false, false)), ["Code", "Chrome", "Spotify"], "no places, and no line before them");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: true, downloads: false }, "", false, false)), ["Code", "Chrome", "Spotify", "|", "Downloads"], "only the Recycle Bin hidden: Downloads and the line stay");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: false, downloads: true }, "", false, true)), ["Code", "Chrome", "Spotify", "|", "RecycleBin", "TaskManager"], "only Downloads hidden: Task Manager still follows the Recycle Bin");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: true, downloads: false }, "code; chrome; spotify", false, false)), ["Downloads"], "all apps ignored with one place left: no lone leading line");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "code; chrome; spotify", false, true)), ["TaskManager"], "all apps ignored and both places hidden: Task Manager alone, no lone leading line");
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "chrome.exe; SPOTIFY", false, false)), ["Code", "|", "RecycleBin", "Downloads"], "by file name or by name");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "chrome", true, false)), ["Code", "|", "Spotify"], "a line between the pinned and the running");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "spotify, chrome", true, false)), ["Code"], "no running app left: no line");
        let store = || {
            vec![DockItem::App(DockApp {
                key: "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into(),
                name: "Spotify".into(),
                pinned: true,
                launch: Some(Launch::Packaged("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into())),
                icon: IconSource::Window(0),
                windows: Vec::new(),
                active: false,
            })]
        };
        assert!(shape(store(), HiddenPlaces::ALL, "Spotify.exe", false, false).is_empty(), "a Store app by the program name people know");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 887: Windows keeps a picture for each state of the bin, and they are not the same one.
    #[test]
    fn the_recycle_bin_has_its_own_picture_for_full_and_for_empty() {
        let (full, empty) = (recycle_bin_icon(true), recycle_bin_icon(false));
        let (Some(IconSource::Resource { file: ff, index: fi }), Some(IconSource::Resource { file: ef, index: ei })) = (full, empty) else {
            panic!("no DefaultIcon for the bin's states");
        };
        assert!(ff.exists() && ef.exists(), "{ff:?} {ef:?}");
        assert!(!ff.to_string_lossy().contains('%'), "environment variables expanded");
        assert_ne!((&ff, fi), (&ef, ei));
        // and the picture itself comes from the file, not from the shell's icon cache
        let got = crate::dock::iconload::load_levels(&[IconSource::Resource { file: ff, index: fi }], &[64]).expect("the full bin's picture");
        assert_eq!(got.levels[0].width, 64);
    }

    fn task(hwnd: isize, exe: &str, id: Option<&str>) -> Task {
        Task { hwnd, title: format!("w{hwnd}"), pid: hwnd as u32, exe: Some(PathBuf::from(exe)), app_id: id.map(String::from), minimized: false, relaunch: None }
    }

    fn group(tasks: Vec<Task>) -> (String, Vec<Task>) {
        let k = tasks[0].group();
        (k, tasks)
    }

    fn pin(name: &str, exe: Option<&str>, id: Option<&str>) -> PinnedApp {
        PinnedApp {
            name: name.into(),
            aumid: id.map(|s| s.to_lowercase()),
            exe: exe.map(|s| s.to_lowercase()),
            launch: Launch::Link(PathBuf::from(format!(r"C:\pins\{name}.lnk"))),
            icon: IconSource::File(PathBuf::from(exe.unwrap_or("x.exe"))),
        }
    }

    #[test]
    fn a_running_program_takes_the_picture_its_start_menu_shortcut_was_given() {
        let mut items = merge_with(&[], vec![group(vec![task(1, r"C:\p\player.exe", None)]), group(vec![task(2, r"C:\o\other.exe", None)])], 0, |_| true, &|_| true);
        let chosen = IconSource::File(PathBuf::from(r"C:\Users\u\AppData\Roaming\player\icons\official.ico"));
        use_start_menu_icons(&mut items, |p| (p == Path::new(r"C:\p\player.exe")).then(|| chosen.clone()));
        let icons: Vec<IconSource> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.icon.clone()) } else { None }).collect();
        assert_eq!(icons, vec![chosen, IconSource::File(PathBuf::from(r"C:\o\other.exe"))]);
    }

    #[test]
    fn running_apps_keep_the_order_they_were_first_seen_in_when_one_is_activated() {
        let keys = |g: &[(String, Vec<Task>)]| g.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let terminal = || group(vec![task(1, r"C:\t\terminal.exe", None)]);
        let discord = || group(vec![task(2, r"C:\d\discord.exe", None)]);
        let notepad = || group(vec![task(3, r"C:\n\notepad.exe", None)]);
        let mut seen = Vec::new();
        // first look: the Z order of that moment is the order
        let first = keep_order(&mut seen, vec![terminal(), discord()]);
        let order = keys(&first);
        // Discord is clicked: it is now first in Z order, and nothing moves
        assert_eq!(keys(&keep_order(&mut seen, vec![discord(), terminal()])), order);
        // a new app joins at the end, wherever it is in Z order
        let with_new = keep_order(&mut seen, vec![notepad(), discord(), terminal()]);
        assert_eq!(keys(&with_new)[..2], order[..]);
        assert_eq!(keys(&with_new).len(), 3);
        // the first app closes: the others close the gap in the same order; when it comes back it takes the end
        let without = keep_order(&mut seen, vec![notepad(), discord()]);
        assert_eq!(keys(&without), vec![order[1].clone(), keys(&with_new)[2].clone()]);
        let back = keep_order(&mut seen, vec![terminal(), notepad(), discord()]);
        assert_eq!(keys(&back)[2], order[0]);
        // the same list twice changes nothing; a group with no window is not remembered
        assert_eq!(keys(&keep_order(&mut seen, vec![discord(), terminal(), notepad()])), keys(&back));
        let mut empty_seen = Vec::new();
        keep_order(&mut empty_seen, vec![("x".to_string(), Vec::new())]);
        assert!(empty_seen.is_empty());
    }

    fn app_of(key: &str, launch: Option<Launch>, icon: IconSource) -> DockApp {
        DockApp { key: key.into(), name: "x".into(), pinned: false, launch, icon, windows: vec![1], active: false }
    }

    #[test]
    fn a_launcher_without_an_icon_does_not_hide_the_window_programs_icon() {
        let r = Relaunch { program: PathBuf::from(r"C:\apps\argus-launcher.exe"), args: String::new(), name: None, icon: None };
        let exe = PathBuf::from(r"C:\apps\argus-admin.exe");
        assert_eq!(relaunch_icon(&r, Some(&exe), |p| p == exe.as_path()), IconSource::File(exe.clone()), "a stub yields to the window's program");
        assert_eq!(relaunch_icon(&r, Some(&exe), |_| true), IconSource::File(r.program.clone()), "a launcher with its own icon still wins");
        assert_eq!(relaunch_icon(&r, None, |_| false), IconSource::File(r.program.clone()), "with no window program there is nothing better");
    }

    #[test]
    fn a_pin_to_an_iconless_launcher_uses_the_running_programs_icon() {
        let stub = r"C:\apps\argus-launcher.exe";
        let real = r"C:\apps\argus-admin.exe";
        let window = || {
            let mut t = task(7, real, Some("dev.argus.taskmanager"));
            t.relaunch = Some(Relaunch { program: PathBuf::from(stub), args: String::new(), name: None, icon: None });
            t
        };
        let pins = vec![pin("Argus", Some(stub), None)];
        let items = merge_with(&pins, vec![group(vec![window()])], 0, |p| !p.to_string_lossy().contains("launcher"), &|_| true);
        assert_eq!(apps(&items)[0].icon, IconSource::File(PathBuf::from(real)), "a pinned stub yields to the window's program");
        let items = merge_with(&pins, vec![group(vec![window()])], 0, |_| true, &|_| true);
        assert_eq!(apps(&items)[0].icon, IconSource::File(PathBuf::from(stub)), "a launcher with its own icon keeps the pin's");
    }

    #[test]
    fn a_jump_list_is_looked_up_by_the_packaged_id_and_the_program_whichever_the_app_has() {
        let exe = PathBuf::from(r"C:\a\Code.exe");
        // a classic program started from its file
        let (aumid, found) = jump_identity(&app_of(r"c:\a\code.exe", Some(Launch::Exe { path: exe.clone(), args: String::new() }), IconSource::Window(1)));
        assert_eq!((aumid, found), (None, Some(exe.clone())));
        // a packaged app: its id, and no program
        let (aumid, found) = jump_identity(&app_of("microsoft.paint_8wekyb3d8bbwe!app", Some(Launch::Packaged("Microsoft.Paint_8wekyb3d8bbwe!App".into())), IconSource::Window(1)));
        assert_eq!((aumid.as_deref(), found), (Some("Microsoft.Paint_8wekyb3d8bbwe!App"), None));
        // a running app whose launch is not known: the id from its key, the program from an icon that is an .exe (not from any other file)
        let (aumid, found) = jump_identity(&app_of("vendor.app_abc!main", None, IconSource::File(exe.clone())));
        assert_eq!((aumid.as_deref(), found), (Some("vendor.app_abc!main"), Some(exe)));
        let (aumid, found) = jump_identity(&app_of("pid:42", None, IconSource::File(PathBuf::from(r"C:\a\doc.txt"))));
        assert_eq!((aumid, found), (None, None));
    }

    fn apps(items: &[DockItem]) -> Vec<&DockApp> {
        items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None }).collect()
    }

    #[test]
    fn only_a_non_minimized_foreground_window_gets_the_wide_mark() {
        let exe = r"C:\d\discord.exe";
        for pins in [vec![], vec![pin("Discord", Some(exe), None)]] {
            let mut first = task(10, exe, None);
            first.minimized = true;
            for (foreground, minimized, active) in [(0, false, false), (99, false, false), (11, false, true), (10, true, false), (10, false, false)] {
                let mut second = task(11, exe, None);
                second.minimized = minimized;
                let items = merge_with(&pins, vec![group(vec![first.clone(), second])], foreground, |_| true, &|_| false);
                let a = apps(&items);
                assert_eq!(a.len(), 1);
                assert_eq!(a[0].windows, vec![10, 11]);
                assert_eq!(a[0].active, active, "foreground {foreground}, second minimized {minimized}");
            }
        }
    }

    #[test]
    fn pinned_first_in_their_order_then_the_other_running_apps_then_the_places() {
        let pins = vec![pin("Chrome", Some(r"C:\a\chrome.exe"), None), pin("Code", Some(r"C:\b\code.exe"), Some("Microsoft.VisualStudioCode")), pin("Paint", Some(r"C:\c\mspaint.exe"), None)];
        let groups = vec![
            group(vec![task(10, r"C:\z\notepad.exe", None)]),
            group(vec![task(11, r"C:\b\code.exe", Some("Microsoft.VisualStudioCode")), task(12, r"C:\b\code.exe", Some("Microsoft.VisualStudioCode"))]),
            group(vec![task(13, r"C:\a\Chrome.exe", None)]),
            group(vec![task(14, r"C:\y\other.exe", None)]),
        ];
        let items = merge(&pins, groups, 12);
        let a = apps(&items);
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Chrome", "Code", "Paint", "Notepad", "Other"]);
        assert_eq!(a.iter().map(|a| a.pinned).collect::<Vec<_>>(), vec![true, true, true, false, false]);
        assert_eq!(a[0].windows, vec![13]);
        assert_eq!(a[1].windows, vec![11, 12]);
        assert!(a[2].windows.is_empty(), "Paint is pinned and not running");
        assert!(a[1].active && !a[0].active && !a[3].active);
        assert_eq!(items[5], DockItem::Separator);
        assert_eq!(items[6], DockItem::Place(Place::RecycleBin));
        assert_eq!(items[7], DockItem::Place(Place::Downloads));
        assert_eq!(items.len(), 8);
    }

    #[test]
    fn the_control_panel_is_not_file_explorer() {
        let explorer = r"C:\Windows\explorer.exe";
        let items = merge(&[], vec![group(vec![task(1, explorer, Some("Microsoft.Windows.ControlPanel"))]), group(vec![task(2, explorer, None)])], 0);
        let apps: Vec<&DockApp> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None }).collect();
        assert_eq!(apps[0].icon, IconSource::Shell("shell:ControlPanelFolder".into()));
        assert_eq!(apps[0].name, "w1", "the window's title, not \"Explorer\"");
        assert_eq!(apps[1].icon, IconSource::File(PathBuf::from(explorer)), "a folder window stays File Explorer");
    }

    #[test]
    fn a_running_group_is_taken_by_one_pin_only() {
        // two pins of the same program (two profiles): the first takes the windows, the second is just a launcher
        let pins = vec![pin("Chrome", Some(r"C:\a\chrome.exe"), None), pin("Chrome (work)", Some(r"C:\a\chrome.exe"), None)];
        let items = merge(&pins, vec![group(vec![task(1, r"C:\a\chrome.exe", None)])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![1]);
        assert!(a[1].windows.is_empty());
    }

    #[test]
    fn a_pin_matches_by_app_id_then_by_program() {
        let t = |exe: &str, id: Option<&str>| vec![task(1, exe, id)];
        let p = pin("X", Some(r"C:\x\x.exe"), Some("Vendor.X"));
        assert!(pin_matches(&p, "vendor.x", &t(r"C:\other.exe", Some("Vendor.X"))), "same app id");
        assert!(pin_matches(&p, "something.else", &t(r"C:\X\x.exe", Some("Something.Else"))), "the window names itself differently: same program");
        assert!(!pin_matches(&p, "vendor.y", &t(r"C:\y\y.exe", Some("Vendor.Y"))));
        let no_exe = pin("Store app", None, Some("Pkg_abc!App"));
        assert!(pin_matches(&no_exe, "pkg_abc!app", &[]));
        assert!(!pin_matches(&no_exe, r"c:\x\x.exe", &t(r"C:\x\x.exe", None)));
        // a pin with a program path equal to the group key (a window without an app id)
        let q = pin("Q", Some(r"C:\q\q.exe"), None);
        assert!(pin_matches(&q, r"c:\q\q.exe", &t(r"C:\q\q.exe", None)));
    }

    #[test]
    fn a_window_that_names_what_starts_it_again_is_that_program() {
        use crate::tasklist::relaunch_of;
        // Steam: the window is the helper's, it names steam.exe
        let mut w = task(7, "C:/Steam/bin/cef/steamwebhelper.exe", Some("Valve.Steam.Client"));
        w.relaunch = relaunch_of(r#""C:/Steam/steam.exe" -foreground"#, Some("@C:/Steam/steam.exe,-1".into()));
        let items = merge(&[], vec![group(vec![w.clone()])], 0);
        let DockItem::App(a) = &items[0] else { panic!("an app") };
        assert_eq!(a.launch, Some(Launch::Exe { path: PathBuf::from("C:/Steam/steam.exe"), args: "-foreground".into() }));
        assert_eq!(a.name, "Steam", "named after what is started, not after the helper");
        let chosen = |has_icon: fn(&Path) -> bool| running_app_with("valve.steam.client", &[w.clone()], 0, has_icon, &|_| true).icon;
        assert_eq!(chosen(|_| true), IconSource::File(PathBuf::from("C:/Steam/steam.exe")), "a launcher with an icon still supplies it");
        assert_eq!(chosen(|_| false), IconSource::File(PathBuf::from("C:/Steam/bin/cef/steamwebhelper.exe")), "a stub without one does not");
        // a pin of steam.exe (Steam's own shortcut) takes that window: not a pin and a second, running Steam
        let steam = pin("Steam", Some("c:/steam/steam.exe"), None);
        assert!(pin_matches(&steam, "valve.steam.client", &[w.clone()]));
        let other = pin("Other", Some("c:/o/o.exe"), None);
        assert!(!pin_matches(&other, "valve.steam.client", &[w]));
    }

    #[test]
    fn packaged_apps_start_by_their_id_and_others_by_their_program() {
        let items = merge(
            &[],
            vec![
                group(vec![task(1, r"C:\Windows\System32\ApplicationFrameHost.exe", Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"))]),
                group(vec![task(2, r"C:\p\chrome.exe", Some("Chrome"))]),
            ],
            0,
        );
        let a = apps(&items);
        assert_eq!(a[0].launch, Some(Launch::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into())));
        assert_eq!(a[0].icon, IconSource::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!(a[1].launch, Some(Launch::Exe { path: PathBuf::from(r"C:\p\chrome.exe"), args: String::new() }));
        assert_eq!(a[1].icon, IconSource::File(PathBuf::from(r"C:\p\chrome.exe")));
        assert_eq!(a[1].name, "Chrome");
    }

    #[test]
    fn a_program_nobody_can_name_still_gets_a_button() {
        let t = Task { hwnd: 5, title: "Secret".into(), pid: 9, exe: None, app_id: None, minimized: false, relaunch: None };
        let items = merge(&[], vec![group(vec![t])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].launch, None);
        assert_eq!(a[0].icon, IconSource::Window(5));
        assert_eq!(a[0].name, "Secret");
        assert_eq!(a[0].key, "pid:9");
    }

    #[test]
    fn a_web_app_and_its_browser_keep_their_own_windows() {
        const CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let browser = pin("Chrome", Some(CHROME), Some("Chrome"));
        let web = pin("NotebookLM", Some(r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe"), Some("Chrome._crx_abcdefghijklmnop"));
        let app_window = task(1, CHROME, Some("Chrome._crx_abcdefghijklmnop"));
        let tab = task(2, CHROME, Some("Chrome"));
        // the web app's window goes to its own pin, though the browser's pin comes first and runs the same program
        let items = merge(&[browser.clone(), web.clone()], vec![group(vec![tab.clone()]), group(vec![app_window])], 0);
        let windows = |i: usize| match &items[i] {
            DockItem::App(a) => a.windows.clone(),
            _ => panic!("not an app"),
        };
        assert_eq!(windows(0), vec![2], "the browser has its own window only");
        assert_eq!(windows(1), vec![1], "the web app has its window");
        // the web app closed: its pin does not take the browser's window
        let items = merge(&[web, browser], vec![group(vec![tab])], 0);
        assert!(matches!(&items[0], DockItem::App(a) if a.windows.is_empty()));
        assert!(matches!(&items[1], DockItem::App(a) if a.windows == vec![2]));
    }

    #[test]
    fn a_firefox_site_and_its_browser_keep_their_own_windows() {
        const FIREFOX: &str = r"C:\Program Files\Mozilla Firefox\firefox.exe";
        const SITE: &str = "123e4567-e89b-12d3-a456-426614174000";
        let browser = pin("Firefox", Some(FIREFOX), Some("308046B0AF4A39CB"));
        let site = pin("eBay", Some(FIREFOX), Some(SITE));
        let site_window = task(1, FIREFOX, Some(SITE));
        let tab = task(2, FIREFOX, Some("308046B0AF4A39CB"));
        // the packaged form of the site id is a site of its own too
        let packaged = "mozilla.firefox_n80bbvh6b1yt2!app:taskbartab-123e4567-e89b-12d3-a456-426614174000";
        assert!(!pin_matches(&browser, packaged, &[task(3, FIREFOX, Some(packaged))]));
        // the site window goes to its own pin though the browser pin comes first and runs the same program (issue 2687)
        let items = merge(&[browser.clone(), site.clone()], vec![group(vec![site_window]), group(vec![tab.clone()])], 0);
        let windows = |i: usize| match &items[i] {
            DockItem::App(a) => a.windows.clone(),
            _ => panic!("not an app"),
        };
        assert_eq!(windows(0), vec![2], "the browser has its own window only");
        assert_eq!(windows(1), vec![1], "the site has its window");
        // the site closed: its pin does not take the browser window
        let items = merge(&[site, browser], vec![group(vec![tab])], 0);
        assert!(matches!(&items[0], DockItem::App(a) if a.windows.is_empty()));
        assert!(matches!(&items[1], DockItem::App(a) if a.windows == vec![2]));
    }

    #[test]
    fn a_store_app_hosted_by_edge_keeps_its_own_place() {
        const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        const PRIME: &str = "AmazonVideo.PrimeVideo_pwbj9vvecjh7j!App";
        let edge = pin("Microsoft Edge", Some(EDGE), Some("msedge"));
        let prime = pin("Prime Video", Some(EDGE), Some(PRIME));
        let prime_window = task(1, EDGE, Some(PRIME));
        let edge_window = task(2, EDGE, Some("msedge"));
        let items = merge(&[edge.clone(), prime.clone()], vec![group(vec![prime_window.clone()]), group(vec![edge_window.clone()])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![2], "Edge keeps its own window");
        assert_eq!(a[1].windows, vec![1], "the Store app has its window");
        let items = merge(&[edge], vec![group(vec![prime_window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2, "the Store app stands on its own when only Edge is pinned");
        assert!(a[0].windows.is_empty(), "the Edge pin stays empty");
        assert_eq!(a[1].windows, vec![1]);
        let items = merge(&[prime], vec![group(vec![edge_window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2, "Edge stands on its own when only the Store app is pinned");
        assert!(a[0].windows.is_empty(), "the Store app pin stays empty");
        assert_eq!(a[1].windows, vec![2]);
    }

    #[test]
    fn a_pinned_store_app_takes_its_window_under_another_id_of_the_same_package() {
        // Issue 2524: ChatGPT pinned shows no running mark and a second ChatGPT icon stands apart. Its pinned shortcut and its
        // running window name two entries of one package (the package renamed when the app was unified under OpenAI.Codex), so the
        // ids differ and, since #2400, the shared program could not join them either: the same package is the same app.
        const CHATGPT_EXE: &str = r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe";
        const PINNED: &str = "OpenAI.ChatGPT_2p2nqsd0c76g0!ChatGPT";
        const RUNNING: &str = "OpenAI.Codex_2p2nqsd0c76g0!App";
        let chatgpt = pin("ChatGPT", Some(CHATGPT_EXE), Some(PINNED));
        let window = task(1, CHATGPT_EXE, Some(RUNNING));
        assert!(pin_matches(&chatgpt, &window.group(), std::slice::from_ref(&window)), "another entry of the same package is this app");
        let items = merge(&[chatgpt.clone()], vec![group(vec![window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 1, "one ChatGPT, not a pin and a second icon");
        assert_eq!(a[0].windows, vec![1], "the pin carries the running mark");
        assert!(a[0].pinned && a[0].running());
        // another package on the same program is still another app (issue 2391's rule is untouched)
        let other_window = task(2, CHATGPT_EXE, Some("AmazonVideo.PrimeVideo_pwbj9vvecjh7j!App"));
        assert!(!pin_matches(&chatgpt, &other_window.group(), std::slice::from_ref(&other_window)), "a different package never joins by program");
        // and a window naming no package id at all still does not join a packaged pin by program
        let plain_window = task(3, CHATGPT_EXE, None);
        assert!(!pin_matches(&chatgpt, &plain_window.group(), std::slice::from_ref(&plain_window)), "no package on the window: the host program alone is not this app");
    }

    #[test]
    fn two_of_microsofts_own_apps_on_one_program_stay_apart() {
        // Issue 2522: OneNote showed Sticky Notes' picture in the Dock. Both are Microsoft's packages (one publisher id) and the new
        // Sticky Notes runs in OneNote's program, so the same-publisher rule of issue 2524 joined OneNote's window to the Sticky Notes pin.
        const ONENOTE: &str = r"C:\Program Files\WindowsApps\Microsoft.Office.OneNote_16001.18000.0_x64__8wekyb3d8bbwe\onenote.exe";
        let sticky = pin("Sticky Notes", Some(ONENOTE), Some("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"));
        let window = task(1, ONENOTE, Some("Microsoft.Office.OneNote_8wekyb3d8bbwe!microsoft.onenoteim"));
        assert!(!pin_matches(&sticky, &window.group(), std::slice::from_ref(&window)), "OneNote is not Sticky Notes");
        let items = merge(&[sticky], vec![group(vec![window])], 0);
        assert_eq!(apps(&items).len(), 2, "the pin and OneNote's own icon");
    }

    #[test]
    fn an_installed_site_whose_window_names_no_command_is_known_by_its_id() {
        // Measured: Chrome's "Orbit" app window sets its AppUserModelID only (no relaunch command, name or icon). By its program it
        // was "Chrome" with Chrome's icon; the shell's apps folder knows the id from the app's Start menu shortcut.
        const CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        const ID: &str = "Chrome._crx_nmdapfmgcgajkdlodpddjgclnn";
        let window = task(7, CHROME, Some(ID));
        let items = merge_with(&[], vec![group(vec![window.clone()])], 0, |_| true, &|_| true);
        let a = apps(&items)[0].clone();
        assert_eq!(a.icon, IconSource::Packaged(ID.into()));
        assert_eq!(a.launch, Some(Launch::Packaged(ID.into())));
        // pinned from the dock, it is that app, not the browser
        let pinned = crate::dock::ownpins::pin_from_app(&a).unwrap().to_pinned();
        assert!(pin_matches(&pinned, &window.group(), std::slice::from_ref(&window)));
        let tab = task(8, CHROME, Some("Chrome"));
        // the site's shortcut removed: the shell knows no such id, and the window is the browser's as before
        let gone = merge_with(&[], vec![group(vec![window.clone()])], 0, |_| true, &|_| false);
        assert_eq!(apps(&gone)[0].icon, IconSource::File(CHROME.into()));
        assert!(!pin_matches(&pinned, &tab.group(), std::slice::from_ref(&tab)));
    }

    #[test]
    fn no_pins_no_windows_leaves_the_places_alone() {
        // (no app: nothing for the separator to separate, issue 160)
        let items = merge(&[], vec![], 0);
        assert_eq!(items, vec![DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads)]);
    }

    #[test]
    fn click_decision() {
        assert_eq!(click_action(&[], 7, false), ClickAction::Start, "not running: start it");
        assert_eq!(click_action(&[3, 4], 9, false), ClickAction::Raise(3), "running, not in front: its last used window");
        assert_eq!(click_action(&[3, 4], 4, false), ClickAction::Minimize(4), "in front: minimise the one in front");
        assert_eq!(click_action(&[3, 4], 3, false), ClickAction::Minimize(3));
        assert_eq!(click_action(&[3], 0, false), ClickAction::Raise(3), "nothing in front at all");
        assert_eq!(middle_click_action(), ClickAction::Start, "middle click: another instance");
    }

    /// WPS Office's document window stays the foreground window while minimised; a click must restore it, not minimise it again.
    #[test]
    fn a_minimised_window_that_is_still_in_front_is_restored_by_the_click() {
        assert_eq!(click_action(&[3, 4], 3, true), ClickAction::Raise(3), "the window in front is the minimised one");
        assert_eq!(click_action(&[3, 4], 4, true), ClickAction::Raise(4), "whichever of its windows it is");
        assert_eq!(click_action(&[3], 0, true), ClickAction::Raise(3), "another window in front: its last used one, as before");
    }

    // The shapes below are what this machine has: the taskbar pins Telegram and Spotify by package id; their windows set no id of their
    // own, their processes' packages carry it (`identity::process_aumid`); WhatsApp is running and not pinned.
    const TELEGRAM: &str = "TelegramMessengerLLP.TelegramDesktop_t4vj0pshhgkwm!Telegram.TelegramDesktop.Store";
    const SPOTIFY: &str = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";
    const WHATSAPP: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App";

    fn packaged_pin(name: &str, id: &str) -> PinnedApp {
        PinnedApp { name: name.into(), aumid: Some(id.to_lowercase()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) }
    }

    #[test]
    fn a_packaged_app_is_one_item_whether_pinned_or_not() {
        let pins = vec![packaged_pin("Telegram Desktop", TELEGRAM), packaged_pin("Spotify", SPOTIFY)];
        let tasks = vec![
            task(10, r"C:\Program Files\WindowsApps\telegrammessengerllp.telegramdesktop_7.3.3.0_x64__t4vj0pshhgkwm\telegram.exe", None),
            task(11, r"C:\Program Files\WindowsApps\spotifyab.spotifymusic_1.308.620.0_x64__zpdnekdrzrea0\spotify.exe", None),
            task(12, r"C:\Program Files\WindowsApps\5319275a.whatsappdesktop_2.2642.101.0_x64__cv1g1gvanyjgm\whatsapp.root.exe", None),
        ];
        let ids = |pid: u32| match pid {
            10 => Some(TELEGRAM.to_string()),
            11 => Some(SPOTIFY.to_string()),
            12 => Some(WHATSAPP.to_string()),
            _ => None,
        };
        let items = merge(&pins, crate::tasklist::grouped(super::super::identity::with_process_ids(tasks, ids)), 0);
        let a = apps(&items);
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Telegram Desktop", "Spotify", "Whatsapp.root"], "no second Telegram or Spotify");
        assert_eq!(a[0].windows, vec![10]);
        assert_eq!(a[1].windows, vec![11]);
        assert!(a[0].pinned && a[1].pinned && !a[2].pinned);
        // WhatsApp's icon is its package's logo, not the picture of an exe the shell cannot open
        assert_eq!(a[2].icon, IconSource::Packaged(WHATSAPP.into()));
        assert_eq!(a[2].launch, Some(Launch::Packaged(WHATSAPP.into())));
        // the same windows WITHOUT the process ids are the bug that was seen: two items for each app
        let tasks = vec![task(10, r"C:\Program Files\WindowsApps\telegrammessengerllp.telegramdesktop_7.3.3.0_x64__t4vj0pshhgkwm\telegram.exe", None)];
        let items = merge(&pins[..1], crate::tasklist::grouped(tasks), 0);
        assert_eq!(apps(&items).len(), 2, "the id is what lets the pin and the window meet");
    }

    #[test]
    fn a_pin_and_a_window_that_name_the_same_id_in_other_case_still_meet() {
        let p = packaged_pin("Spotify", SPOTIFY);
        assert!(pin_matches(&p, &SPOTIFY.to_lowercase(), &[]));
        assert!(!pin_matches(&p, &TELEGRAM.to_lowercase(), &[]), "another package");
        assert!(!pin_matches(&p, "spotifyab.spotifymusic_zpdnekdrzrea0!other", &[]), "another app of the same package is another app");
    }

    #[test]
    fn the_icon_chain_tries_the_app_then_its_windows_then_its_package() {
        let t = |h: isize| task(h, r"C:\x\a.exe", None);
        let app = |a: Vec<DockItem>| match a.into_iter().next() {
            Some(DockItem::App(a)) => a,
            _ => panic!("an app"),
        };
        // a plain program: its icon, then up to three of its windows
        let plain = app(merge(&[], vec![group(vec![t(1), t(2), t(3), t(4)])], 0));
        assert_eq!(plain.icon_chain(), vec![IconSource::File(PathBuf::from(r"C:\x\a.exe")), IconSource::Window(1), IconSource::Window(2), IconSource::Window(3)]);
        // a packaged app: its logo is the app's own icon, so it is not asked for twice
        let pk = app(merge(&[], vec![group(vec![task(9, r"C:\p\telegram.exe", Some(TELEGRAM))])], 0));
        assert_eq!(pk.icon_chain(), vec![IconSource::Packaged(TELEGRAM.into()), IconSource::Window(9)]);
        // a pinned program that is not running: only its own icon
        let idle = app(merge(&[pin("Idle", Some(r"C:\i\i.exe"), None)], vec![], 0));
        assert_eq!(idle.icon_chain().len(), 1);
        // a pin with a program path whose windows can supply what the shell cannot: its package logo comes last
        let mut packaged_pin_running = app(merge(&[pin("P", Some(r"C:\i\i.exe"), Some("Pkg.Name_abcdefghijklm!App"))], vec![group(vec![t(5)])], 0));
        packaged_pin_running.windows = vec![5];
        assert_eq!(packaged_pin_running.icon_chain().last(), Some(&IconSource::Packaged("pkg.name_abcdefghijklm!app".into())));
        // ... but a picture the user gave the pin is never replaced by the package logo (issue 785)
        packaged_pin_running.icon = IconSource::File(PathBuf::from(r"C:\icons\mine.ico"));
        assert!(!packaged_pin_running.icon_chain().iter().any(|s| matches!(s, IconSource::Packaged(_))));
    }

    #[test]
    fn a_pin_with_a_picture_of_its_own_keeps_it_while_the_app_runs() {
        // issue 785: the .ico has no icon resources; the merge must not take it for a file without an icon
        let mut p = pin("Firefox", Some(r"C:\f\firefox.exe"), None);
        p.icon = IconSource::File(PathBuf::from(r"C:\icons\fox.ico"));
        let picture_is_an_icon = |f: &Path| super::super::iconload::is_picture_file(f);
        let items = merge_with(&[p], vec![group(vec![task(7, r"C:\f\firefox.exe", None)])], 0, picture_is_an_icon, &|_| true);
        match items.into_iter().next() {
            Some(DockItem::App(a)) => assert_eq!(a.icon, IconSource::File(PathBuf::from(r"C:\icons\fox.ico"))),
            _ => panic!("an app"),
        }
        assert!(super::super::iconload::is_picture_file(Path::new(r"C:\a\B.ICO")));
        assert!(!super::super::iconload::is_picture_file(Path::new(r"C:\a\b.exe")));
    }

    #[test]
    fn packaged_ids_are_recognised() {
        assert!(looks_packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(looks_packaged("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
        assert!(!looks_packaged("Chrome"));
        assert!(!looks_packaged("Microsoft.Windows.Explorer"));
        assert!(!looks_packaged(r"C:\Program Files\x_y!z.exe"));
        assert!(!looks_packaged("Pkg_abc!"));
    }

    #[test]
    fn slots_follow_the_items() {
        let items = merge(&[pin("A", Some("a.exe"), None)], vec![], 0);
        use super::super::hover::Slot::*;
        assert_eq!(slots(&items), vec![Icon, Separator, Icon, Icon]);
    }

    #[test]
    fn chrome_profiles_keep_their_own_pin_icon_and_name() {
        const CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let default_ico = PathBuf::from(r"C:\Users\u\AppData\Local\Google\Chrome\User Data\Default\Google Profile.ico");
        let work_ico = PathBuf::from(r"C:\Users\u\AppData\Local\Google\Chrome\User Data\Profile 28\Google Profile.ico");
        let extra_ico = PathBuf::from(r"C:\Users\u\AppData\Local\Google\Chrome\User Data\Profile 3\Google Profile.ico");

        let pin_default = PinnedApp {
            name: "Personal - Chrome".into(),
            aumid: None,
            exe: Some(CHROME.to_lowercase()),
            launch: Launch::Exe { path: PathBuf::from(CHROME), args: "--profile-directory=Default".into() },
            icon: IconSource::Resource { file: default_ico.clone(), index: 0 },
        };
        let pin_work = PinnedApp {
            name: "Work - Chrome".into(),
            aumid: None,
            exe: Some(CHROME.to_lowercase()),
            launch: Launch::Exe { path: PathBuf::from(CHROME), args: r#"--profile-directory="Profile 28""#.into() },
            icon: IconSource::Resource { file: work_ico.clone(), index: 0 },
        };
        let pins = vec![pin_default.clone(), pin_work.clone()];

        let make_win = |hwnd: isize, aumid: Option<&str>, args: &str, name: &str, ico: &PathBuf| {
            let mut t = task(hwnd, CHROME, aumid);
            t.relaunch = Some(Relaunch {
                program: PathBuf::from(CHROME),
                args: args.into(),
                name: Some(name.into()),
                icon: Some((ico.clone(), 0)),
            });
            t
        };
        let win_default = make_win(10, Some("Chrome"), "--profile-directory=Default", "Personal - Chrome", &default_ico);
        let win_work = make_win(20, Some("Chrome.UserData.Profile28"), r#"--profile-directory="Profile 28""#, "Work - Chrome", &work_ico);
        let win_extra = make_win(30, Some("Chrome.UserData.Profile3"), r#"--profile-directory="Profile 3""#, "Guest - Chrome", &extra_ico);

        // 1. Both idle: distinct keys so their icons never collide in the cache.
        let idle = merge_with(&pins, vec![], 0, |_| true, &|_| true);
        let a = apps(&idle);
        assert_eq!(a.len(), 2);
        assert_ne!(a[0].key, a[1].key, "two idle browser profiles must have distinct keys");
        assert_eq!(a[0].icon, IconSource::Resource { file: default_ico.clone(), index: 0 });
        assert_eq!(a[1].icon, IconSource::Resource { file: work_ico.clone(), index: 0 });

        // 2. Only Profile 28 is open: Pin 1 (Default) must NOT steal it!
        let only_work = merge_with(&pins, vec![group(vec![win_work.clone()])], 20, |_| true, &|_| true);
        let a = apps(&only_work);
        assert_eq!(a.len(), 2);
        assert!(a[0].windows.is_empty(), "Default pin stays idle");
        assert_eq!(a[1].windows, vec![20], "Profile 28 pin claims Profile 28 window");
        assert_eq!(a[1].name, "Work - Chrome");
        assert_eq!(a[1].icon, IconSource::Resource { file: work_ico.clone(), index: 0 });

        // 3. Both open, with Profile 28 appearing first in group order: each still matches its own pin.
        let both = merge_with(&pins, vec![group(vec![win_work.clone()]), group(vec![win_default.clone()])], 20, |_| true, &|_| true);
        let a = apps(&both);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![10]);
        assert_eq!(a[1].windows, vec![20]);

        // 4. Profile 28 window without RelaunchCommand (only AUMID set): still matches Profile 28 pin, not Default.
        let work_aumid_only = task(21, CHROME, Some("Chrome.UserData.Profile28"));
        let aumid_only = merge_with(&pins, vec![group(vec![work_aumid_only])], 0, |_| true, &|_| true);
        let a = apps(&aumid_only);
        assert!(a[0].windows.is_empty());
        assert_eq!(a[1].windows, vec![21]);

        // 5. Third unpinned profile: neither pin steals it; it appears with its own name and icon.
        let with_extra = merge_with(&pins, vec![group(vec![win_extra])], 30, |_| true, &|_| true);
        let a = apps(&with_extra);
        assert_eq!(a.len(), 3);
        assert!(a[0].windows.is_empty() && a[1].windows.is_empty());
        assert_eq!(a[2].name, "Guest - Chrome");
        assert_eq!(a[2].icon, IconSource::Resource { file: extra_ico, index: 0 });

        // 6. A generic Chrome pin (no --profile-directory) matches Default, not Profile 28.
        let generic = pin("Chrome", Some(CHROME), Some("Chrome"));
        let gen_res = merge_with(&[generic], vec![group(vec![win_work]), group(vec![win_default])], 0, |_| true, &|_| true);
        let a = apps(&gen_res);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![10], "generic Chrome pin takes Default");
        assert_eq!(a[1].windows, vec![20], "Profile 28 stays its own icon");
    }

    #[test]
    fn places_know_their_icon_and_open_argument() {
        assert_eq!(Place::RecycleBin.open_argument(), "shell:RecycleBinFolder");
        assert!(!Place::Downloads.open_argument().is_empty());
        assert_eq!(Place::TaskManager.open_argument(), "taskmgr");
        assert!(matches!(Place::RecycleBin.icon_source(), IconSource::Shell(_)));
        assert!(matches!(Place::TaskManager.icon_source(), IconSource::File(_)));
    }
}
