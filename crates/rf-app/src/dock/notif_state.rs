//! What the dock keeps of the notification list while the bell's panel is CLOSED: a count and active app identities (never toast
//! texts), for the bell's badge and per-app notification dots on the dock.
//!
//! It is read once when the dock starts, again when the panel closes (the panel tells what it last saw) and, when the notification
//! folder of Windows changes, once per burst of changes (`rf_win::toasts::hint`: a plain directory-change wait, no polling). So the
//! badge and app dots are as fresh as the last signal; if the folder cannot be watched they are as fresh as the last time the panel
//! was open. The texts of the notifications are never kept here: they are never read by the background hint worker.
//!
//! While the panel is open the folder's changes are not read at all ([`panel_open`]): the panel watches the list itself.
//!
//! Everything starts only with the setting "rustyfiles bildirim panelini kullan" (`dock_own_notifications`, on by default); switched
//! off, the worker and the folder watch end and the bell shows no badge (it opens Windows' own centre as before).

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use gpui_kit::*;
use rf_win::dock::{DockApp, Launch};
use rf_win::tasklist::{BrowserProfile, browser_profile_from_args, browser_profile_from_key, profiles_compatible};
use rf_win::toasts::hint::{Dot, DotCount};
use rf_win::toasts::{self, Access, NotifApp};

use super::right::RightIsland;

pub struct NotifState {
    pub access: Access,
    pub count: usize,
    apps: Vec<NotifApp>,
    /// Highest toast id already seen by focusing each app (keyed by [`notif_key`]). Entries disappear once Windows clears that app's toasts.
    seen: HashMap<String, u32>,
    dot: Option<Dot>,
    /// The bell's panel is open (it reads the list itself, so the worker's hint reads are paused).
    panel_open: bool,
    right: Entity<RightIsland>,
    /// The channel the worker's thread tells through (kept so that a worker started later uses the same task).
    tx: futures::channel::mpsc::UnboundedSender<DotCount>,
}

impl Global for NotifState {}

/// Sets the state up (nothing runs yet): called once, when the right island exists.
pub fn init(right: Entity<RightIsland>, cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<DotCount>();
    cx.set_global(NotifState {
        access: Access::NotAsked,
        count: 0,
        apps: Vec::new(),
        seen: HashMap::new(),
        dot: None,
        panel_open: false,
        right,
        tx,
    });
    cx.spawn(async move |cx| {
        while let Some(c) = rx.next().await {
            cx.update(|cx| apply(c, cx));
        }
    })
    .detach();
    sync(cx);
}

fn apply(c: DotCount, cx: &mut App) {
    if !cx.has_global::<NotifState>() {
        return;
    }
    let (right, bell_changed, apps_changed) = {
        let s = cx.global_mut::<NotifState>();
        // (a count that arrives after the setting went off is not shown)
        if s.dot.is_none() || (s.access == c.access && s.count == c.count && s.apps == c.apps) {
            return;
        }
        let bell_changed = s.access != c.access || s.count != c.count;
        let apps_changed = s.access != c.access || s.apps != c.apps;
        s.access = c.access;
        s.count = c.count;
        s.apps = c.apps;
        prune_seen(&s.apps, &mut s.seen);
        (s.right.clone(), bell_changed, apps_changed)
    };
    if bell_changed {
        redraw_bells(right, cx);
    }
    if apps_changed {
        notify_app_dots(cx);
    }
}

/// Every dock's bell draws again (the badge is read from here by the right island of each monitor's dock, not only by the home one's).
fn redraw_bells(home: Entity<RightIsland>, cx: &mut App) {
    let id = home.entity_id();
    home.update(cx, |_, cx| cx.notify());
    for other in super::host::right_islands(cx) {
        if other.entity_id() != id {
            other.update(cx, |_, cx| cx.notify());
        }
    }
}

/// Updates per-app notification dots across all monitors' middle (and left) islands.
fn notify_app_dots(cx: &mut App) {
    let middles = super::host::middle_islands(cx);
    // Mark already-focused apps seen across every monitor first so an active app never flashes a dot for a newly arrived toast.
    for (_, middle) in &middles {
        let active: Vec<DockApp> = middle.read(cx).active_apps();
        for app in active {
            mark_seen(&app, cx);
        }
    }
    for (_, middle) in middles {
        middle.update(cx, |m, cx| m.notifications_changed(cx));
    }
}

/// Starts or stops the worker to match the setting.
pub fn sync(cx: &mut App) {
    if !cx.has_global::<NotifState>() {
        return;
    }
    let on = cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_notifications);
    let running = cx.global::<NotifState>().dot.is_some();
    if on == running {
        return;
    }
    if on {
        let tx = cx.global::<NotifState>().tx.clone();
        let dot = toasts::hint::start(move |c| {
            let _ = tx.unbounded_send(c);
        });
        log::debug!("notifications: the badge's count is followed (the folder is watched: {})", dot.hinted());
        let s = cx.global_mut::<NotifState>();
        // (switched on while the panel is open: the worker starts paused)
        dot.pause(s.panel_open);
        s.dot = Some(dot);
    } else {
        let right = {
            let s = cx.global_mut::<NotifState>();
            s.dot = None;
            s.count = 0;
            s.apps.clear();
            s.seen.clear();
            s.right.clone()
        };
        redraw_bells(right, cx);
        notify_app_dots(cx);
    }
}

/// The bell's panel opened or went away. While it is open the worker reads nothing for the folder's changes (the panel watches the
/// list itself); when it goes away the worker makes one read for what changed meanwhile.
pub fn panel_open(open: bool, cx: &mut App) {
    if !cx.has_global::<NotifState>() {
        return;
    }
    let s = cx.global_mut::<NotifState>();
    s.panel_open = open;
    if let Some(dot) = s.dot.as_ref() {
        dot.pause(open);
    }
}

/// The number on the bell's badge (issue 1953): the count of notifications, while the badge is worn.
pub fn badge(cx: &App) -> Option<usize> {
    cx.try_global::<NotifState>().filter(|s| s.dot.is_some() && toasts::dot_visible(s.access, s.count)).map(|s| s.count)
}

/// Whether `app` has at least one active Windows toast notification that has not been seen since `app` was last focused.
pub fn has_unseen(app: &DockApp, cx: &App) -> bool {
    cx.try_global::<NotifState>()
        .filter(|s| s.dot.is_some() && s.access.may_read() && !s.apps.is_empty())
        .is_some_and(|s| has_unseen_in(&s.apps, &s.seen, app))
}

/// Marks all currently active Windows toast notifications matching `app` as seen (called when `app` is focused).
/// Returns `true` if any unseen notification was marked seen.
pub fn mark_seen(app: &DockApp, cx: &mut App) -> bool {
    if !cx.has_global::<NotifState>() {
        return false;
    }
    let s = cx.global_mut::<NotifState>();
    if s.dot.is_none() || !s.access.may_read() || s.apps.is_empty() {
        return false;
    }
    mark_seen_in(&s.apps, &mut s.seen, app)
}

/// The open panel found this: the badge and app dots follow at once, and the worker takes it as the reading.
pub fn told_by_panel(access: Access, count: usize, apps: Vec<NotifApp>, cx: &mut App) {
    if !cx.has_global::<NotifState>() {
        return;
    }
    let c = DotCount { access, count, apps };
    if let Some(dot) = cx.global::<NotifState>().dot.as_ref() {
        dot.set(c.clone());
    }
    apply(c, cx);
}

/// The last count (for the panel's first guess at its height before the list has been read).
pub fn last_count(cx: &App) -> usize {
    cx.try_global::<NotifState>().map_or(0, |s| s.count)
}

// ------------------------------------------------------------------ pure matching & seen tracking

fn notif_key(n: &NotifApp) -> String {
    let id = n.app_id.trim();
    if !id.is_empty() {
        format!("id:{}", id.to_ascii_lowercase())
    } else {
        format!("name:{}", n.app.trim().to_ascii_lowercase())
    }
}

fn prune_seen(apps: &[NotifApp], seen: &mut HashMap<String, u32>) {
    if seen.is_empty() {
        return;
    }
    let live: HashSet<String> = apps.iter().map(notif_key).collect();
    seen.retain(|k, _| live.contains(k));
}

fn has_unseen_in(apps: &[NotifApp], seen: &HashMap<String, u32>, app: &DockApp) -> bool {
    apps.iter().any(|n| app_matches_notif(app, n) && seen.get(&notif_key(n)).is_none_or(|&s| n.max_id > s))
}

fn mark_seen_in(apps: &[NotifApp], seen: &mut HashMap<String, u32>, app: &DockApp) -> bool {
    let mut changed = false;
    for n in apps {
        if !app_matches_notif(app, n) {
            continue;
        }
        let key = notif_key(n);
        let entry = seen.entry(key).or_insert(0);
        if n.max_id > *entry {
            *entry = n.max_id;
            changed = true;
        }
    }
    changed
}

fn package_family(aumid: &str) -> Option<&str> {
    let (family, entry) = aumid.split_once('!')?;
    if !entry.is_empty() && family.contains('_') && !family.contains('\\') && !family.contains('/') {
        Some(family)
    } else {
        None
    }
}

fn strip_profile_tag(key: &str) -> &str {
    key.split_once("#profile=").map_or(key, |(base, _)| base)
}

fn app_profile(app: &DockApp) -> Option<BrowserProfile> {
    if let Some(p) = browser_profile_from_key(&app.key) {
        return Some(p);
    }
    match &app.launch {
        Some(Launch::Exe { args, .. }) => browser_profile_from_args(args),
        Some(Launch::Packaged(id)) => browser_profile_from_key(id),
        _ => None,
    }
}

fn app_aumids(app: &DockApp) -> Vec<String> {
    let mut out = Vec::new();
    let base = strip_profile_tag(&app.key).trim().to_ascii_lowercase();
    if !base.is_empty() && !base.starts_with("win:") && !base.contains('\\') && !base.contains('/') {
        out.push(base);
    }
    if let Some(Launch::Packaged(id)) = &app.launch {
        let lower = id.trim().to_ascii_lowercase();
        if !lower.is_empty() && !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}

fn app_exe_lower(app: &DockApp) -> Option<String> {
    if let Some(Launch::Exe { path, .. }) = &app.launch {
        return Some(path.to_string_lossy().to_ascii_lowercase());
    }
    let base = strip_profile_tag(&app.key);
    if base.contains('\\') || base.contains('/') {
        return Some(base.to_ascii_lowercase());
    }
    None
}

/// Whether a Windows toast summary `notif` belongs to dock item `app`. Pure.
pub(crate) fn app_matches_notif(app: &DockApp, notif: &NotifApp) -> bool {
    let notif_id = notif.app_id.trim().to_ascii_lowercase();
    let app_prof = app_profile(app);
    let notif_prof = browser_profile_from_key(&notif_id);
    if !profiles_compatible(app_prof.as_ref(), notif_prof.as_ref()) {
        return false;
    }

    let aumids = app_aumids(app);
    if !notif_id.is_empty() {
        // 1. Exact AUMID match (covers packaged apps like WhatsApp and Win32 apps with explicit AUMIDs).
        if aumids.iter().any(|id| id == &notif_id) {
            return true;
        }
        // 2. Same MSIX package family (covers background toast entrypoints like `PkgFamily!BackgroundTask` vs `PkgFamily!App`).
        if let Some(nf) = package_family(&notif_id) {
            if aumids.iter().any(|id| package_family(id) == Some(nf)) {
                return true;
            }
            // If both carry packaged families and they differ, they are definitely distinct Store apps.
            if aumids.iter().any(|id| package_family(id).is_some()) {
                return false;
            }
        }
        // 3. Executable path match (some Win32 apps report their exe path as their AUMID).
        if (notif_id.contains('\\') || notif_id.contains('/'))
            && app_exe_lower(app).is_some_and(|exe| exe == notif_id)
        {
            return true;
        }
    }

    // 4. Display-name fallback for Win32/Electron apps (e.g. Discord, Telegram, Slack) whose toast AUMID differs from their exe path.
    let notif_name = notif.app.trim();
    let app_name = app.name.trim();
    if !notif_name.is_empty() && !app_name.is_empty() && notif_name.eq_ignore_ascii_case(app_name) {
        // Avoid assigning a generic browser toast to a specific non-default browser profile.
        if app_prof.is_some() && notif_prof.is_none() {
            return false;
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use rf_win::dock::{DockApp, IconSource, Launch};
    use rf_win::toasts::NotifApp;

    // Explicit imports instead of `super::*` so `gpui_kit::*`'s `test` macro does not shadow built-in `#[test]`.
    use super::{app_matches_notif, has_unseen_in, mark_seen_in, prune_seen};

    fn whatsapp_app(running: bool) -> DockApp {
        DockApp {
            key: "5319275a.whatsappdesktop_cv1g1gvanyjgm!app".into(),
            name: "WhatsApp".into(),
            pinned: true,
            windows: if running { vec![42] } else { vec![] },
            active: false,
            icon: IconSource::Packaged("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into()),
            launch: Some(Launch::Packaged("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into())),
        }
    }

    #[test]
    fn whatsapp_matches_exact_aumid_and_same_package_family() {
        let app = whatsapp_app(false);
        assert!(app_matches_notif(
            &app,
            &NotifApp { app_id: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into(), app: "WhatsApp".into(), max_id: 10 },
        ));
        assert!(app_matches_notif(
            &app,
            &NotifApp { app_id: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!WhatsAppBackground".into(), app: "".into(), max_id: 11 },
        ));
        assert!(!app_matches_notif(
            &app,
            &NotifApp { app_id: "OtherVendor.OtherApp_abcdef1234567!App".into(), app: "WhatsApp".into(), max_id: 12 },
        ));
    }

    #[test]
    fn win32_display_name_matches_without_leaking_across_chrome_profiles() {
        let discord = DockApp {
            key: r"c:\users\u\appdata\local\discord\app-1\discord.exe".into(),
            name: "Discord".into(),
            pinned: true,
            windows: vec![1],
            active: false,
            icon: IconSource::File(PathBuf::from(r"C:\Users\u\AppData\Local\Discord\app-1\Discord.exe")),
            launch: Some(Launch::Exe { path: PathBuf::from(r"C:\Users\u\AppData\Local\Discord\app-1\Discord.exe"), args: String::new() }),
        };
        assert!(app_matches_notif(
            &discord,
            &NotifApp { app_id: "com.squirrel.Discord.Discord".into(), app: "Discord".into(), max_id: 5 },
        ));

        let work_chrome = DockApp {
            key: r"c:\program files\google\chrome\application\chrome.exe#profile=profile28".into(),
            name: "Work - Chrome".into(),
            pinned: true,
            windows: vec![],
            active: false,
            icon: IconSource::File(PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe")),
            launch: Some(Launch::Exe {
                path: PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                args: r#"--profile-directory="Profile 28""#.into(),
            }),
        };
        assert!(!app_matches_notif(
            &work_chrome,
            &NotifApp { app_id: "Chrome.Default".into(), app: "Work - Chrome".into(), max_id: 9 },
        ));
        assert!(!app_matches_notif(
            &work_chrome,
            &NotifApp { app_id: "Chrome".into(), app: "Work - Chrome".into(), max_id: 9 },
        ));
    }

    #[test]
    fn seen_lifecycle_shows_clears_on_focus_retriggers_on_new_toast_and_prunes_on_dismiss() {
        let app = whatsapp_app(true);
        let mut seen = HashMap::new();
        let first = vec![NotifApp { app_id: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into(), app: "WhatsApp".into(), max_id: 100 }];

        assert!(has_unseen_in(&first, &seen, &app), "new WhatsApp toast lights the dot");
        assert!(mark_seen_in(&first, &mut seen, &app), "focusing WhatsApp marks it seen");
        assert!(!has_unseen_in(&first, &seen, &app), "dot clears once focused");
        assert!(!mark_seen_in(&first, &mut seen, &app), "already seen: no extra change");

        // A second message arrives with a higher toast id while WhatsApp is not in front.
        let second = vec![NotifApp { app_id: "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App".into(), app: "WhatsApp".into(), max_id: 101 }];
        assert!(has_unseen_in(&second, &seen, &app), "newer toast id re-triggers the dot");

        // Once dismissed in Windows, the dot clears and the seen entry is pruned.
        let empty: Vec<NotifApp> = Vec::new();
        prune_seen(&empty, &mut seen);
        assert!(seen.is_empty());
        assert!(!has_unseen_in(&empty, &seen, &app));
    }
}
