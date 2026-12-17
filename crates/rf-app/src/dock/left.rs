//! The left island: the Windows logo (opens the Start menu), the search field (opens rustyfiles' quick search) and, at its right end,
//! the weather: for the PC's position when "Konumumu kullan" is on and Windows gives it, else for the city the user typed in Settings
//! (the order is in `rf_win::weather_location`).
//!
//! ON A SECONDARY MONITOR (`mon` is not the home dock) the island has the logo and the search and no weather (that is the primary
//! monitor's); on a narrow monitor the search field is a button as big as the logo (`rf_win::dock::monitors::content`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_win::dock::monitors::{Content, Search};
use rf_win::weather::{Observation, Outcome};
use rf_win::weather_location::LocatedWeather;

use super::backdrop::IslandGlass;
use super::host::{Kind, MonId};
use super::plan::{self, WeatherPicture};
use super::reorder;
use super::start_button::{self, StartButton};
use super::weather_text;
use crate::t;

pub struct LeftIsland {
    glass: Rc<RefCell<IslandGlass>>,
    /// The monitor whose dock this island is on.
    mon: MonId,
    /// The search shows as a field or, on a narrow secondary monitor, as a button (what the host's layout last said).
    search: Search,
    city: String,
    /// The weather is for the PC's position (the city is the fallback).
    location: bool,
    weather: Option<Observation>,
    /// The display has room for the condition line under the temperature (see `plan::condition_line_fits`); on a narrow display it is
    /// the first thing to go.
    condition_room: bool,
    /// Bumped whenever the source changes: a weather task of an older source ends when it sees it.
    weather_gen: u64,
    /// The width last reported to the host (logical px).
    reported: f32,
    /// The Start button's states and motion (`start_button.rs`), and the clock its events are timed on.
    button: StartButton,
    t0: Instant,
    /// How many launchers stand at the island's right end: the pinned apps that are not running, with `Settings::dock_pins_left` (the
    /// home dock's middle island holds them and tells this one, `MiddleIsland::set_left_pins`).
    pins_n: usize,
    /// The left-island launcher a press began on, and the pointer's coordinate along the row (glass-relative dock units).
    pin_press_at: Option<(usize, f32)>,
    /// The launcher drag in progress (`reorder.rs`).
    pin_drag: Option<reorder::Drag>,
    /// Slides after a drop or cancellation: per-slot slide, end time (ms), and duration (ms).
    pin_settle: Option<(Vec<reorder::Slide>, u64, u32)>,
    /// The release that ended a drag must not launch the app under the pointer.
    pin_swallow_click: bool,
    /// A right press that cancelled a launcher drag must not open a context menu.
    pin_right: reorder::RightGuard,
    /// Watches Escape and lost mouse releases while a launcher is being dragged.
    pin_drag_watch: Option<Task<()>>,
    custom_icon_key: (String, u32),
    custom_icon_gen: u64,
    custom_icon: Option<Arc<RenderImage>>,
}

/// A launcher's square, the space between two, and the space before the first (dock units).
const PIN: f32 = plan::BUTTON;
const PIN_GAP: f32 = 4.0;
const PIN_START_GAP: f32 = plan::WEATHER_GAP;

/// Length of `n` launchers without the leading gap (dock units).
fn pins_row_len(n: usize) -> f32 {
    if n == 0 { 0.0 } else { n as f32 * PIN + (n - 1) as f32 * PIN_GAP }
}

/// Slots `(offset, size)` in glass-relative dock units for `n` launchers starting at `origin`.
fn pin_slots_from(origin: f32, n: usize) -> Vec<(f32, f32)> {
    (0..n).map(|i| (origin + i as f32 * (PIN + PIN_GAP), PIN)).collect()
}

/// What `n` launchers add to the island's width.
pub(super) fn pins_extra(n: usize) -> f32 {
    if n == 0 { 0.0 } else { PIN_START_GAP + pins_row_len(n) }
}

impl LeftIsland {
    pub fn new(glass: Rc<RefCell<IslandGlass>>, mon: MonId, city: &str, location: bool, content: Content, cx: &mut Context<Self>) -> Self {
        let mut me = LeftIsland {
            glass,
            mon,
            search: content.search,
            city: String::new(),
            location: false,
            weather: None,
            condition_room: true,
            weather_gen: 0,
            reported: if mon.is_home() { plan::left_width(None) } else { plan::left_width_secondary(content.search) },
            button: StartButton::new(),
            t0: Instant::now(),
            pins_n: 0,
            pin_press_at: None,
            pin_drag: None,
            pin_settle: None,
            pin_swallow_click: false,
            pin_right: reorder::RightGuard::default(),
            pin_drag_watch: None,
            custom_icon_key: (String::new(), 0),
            custom_icon_gen: 0,
            custom_icon: None,
        };
        me.sync_hover_grow(cx);
        me.set_weather_source(city, location, cx);
        me
    }

    pub fn width(&self) -> f32 {
        if !self.mon.is_home() {
            // (no weather here: it is the primary monitor's)
            return plan::left_width_secondary(self.search);
        }
        self.base_width() + pins_extra(self.pins_n)
    }

    /// How many launchers stand at the island's right end (the pinned apps that are not running, with `dock_pins_left`).
    pub(super) fn pins(&self) -> usize {
        self.pins_n
    }

    /// The width without the launchers: the padding, the logo, the search, the weather, the padding.
    fn base_width(&self) -> f32 {
        let temp = self.weather.map(|o| o.text());
        plan::left_width_lines(temp.as_deref(), self.condition_text())
    }

    /// The middle island has `n` launchers for this island now (issue 137): it takes its new width and draws them.
    pub fn pins_changed(&mut self, n: usize, cx: &mut Context<Self>) {
        if self.pins_n != n {
            self.pins_n = n;
            self.pin_press_at = None;
            self.pin_drag = None;
            self.pin_drag_watch = None;
            self.pin_settle = None;
            self.report_width(cx);
        }
        cx.notify();
    }

    /// Start coordinate of the first launcher along the island's main axis (glass-relative dock units).
    fn pin_origin(&self, cx: &App) -> f32 {
        if super::host::vertical(cx) {
            self.wanted_length(cx) - plan::SIDE_PAD - pins_extra(self.pins_n) + PIN_START_GAP
        } else {
            self.base_width() - plan::SIDE_PAD + PIN_START_GAP
        }
    }

    /// Converts a window logical point to glass-relative dock units `(main, cross)`.
    fn glass_point(&self, at: Point<Pixels>, cx: &App) -> (f32, f32) {
        let k = super::host::side_size_on(self.mon, cx);
        let [ml, mt, ..] = super::host::insets_on(self.mon, Kind::Left, cx).margins;
        let point = ((f32::from(at.x) - ml) / k, (f32::from(at.y) - mt) / k);
        if super::host::vertical(cx) { (point.1, point.0) } else { point }
    }

    fn pin_glass_rect(&self, cx: &App) -> [f32; 4] {
        [0.0, 0.0, self.wanted_length(cx), super::host::side_height_on(self.mon, cx)]
    }

    fn pin_pressed(&mut self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        let (x, _) = self.glass_point(at, cx);
        self.pin_press_at = Some((ix, x));
        self.pin_swallow_click = false;
        self.pin_right.press(false);
    }

    fn pin_drag_pointer(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let left = ev.pressed_button == Some(MouseButton::Left);
        let (x, y) = self.glass_point(ev.position, cx);
        if self.pin_drag.is_none() {
            let Some((ix, x0)) = self.pin_press_at else { return };
            if !left {
                self.pin_press_at = None;
                return;
            }
            if reorder::press_kind(x - x0) != reorder::Press::Drag {
                return;
            }
            self.begin_pin_drag(ix, x, cx);
            if self.pin_drag.is_none() {
                return;
            }
        }
        if !left {
            self.end_pin_drag(false, cx);
            return;
        }
        let now = self.now_ms();
        let slots = pin_slots_from(self.pin_origin(cx), self.pins_n);
        let glass = self.pin_glass_rect(cx);
        if self.pin_drag.as_mut().is_some_and(|d| d.moved(x, y, glass, &slots, now)) {
            cx.notify();
        }
    }

    fn begin_pin_drag(&mut self, ix: usize, x: f32, cx: &mut Context<Self>) {
        if self.pins_n < 2 || cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_lock_icons) {
            return;
        }
        let slots = pin_slots_from(self.pin_origin(cx), self.pins_n);
        let dur = if crate::settings::animations() { reorder::SLIDE_MS } else { 0 };
        let bounce = plan::lively_bounce(cx.try_global::<crate::settings::Settings>());
        let Some(drag) = reorder::Drag::begin(vec![reorder::Kind::Pinned; self.pins_n], ix, x, &slots, dur, bounce) else { return };
        self.pin_drag = Some(drag);
        self.pin_settle = None;
        self.pin_swallow_click = true;
        self.watch_pin_drag(cx);
        cx.notify();
    }

    fn watch_pin_drag(&mut self, cx: &mut Context<Self>) {
        self.pin_drag_watch = Some(cx.spawn(async move |this, cx| {
            let mut up = 0u32;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(40)).await;
                let go = this.update(cx, |me, cx| {
                    if me.pin_drag.is_none() {
                        return false;
                    }
                    up = if rf_win::dock::panel::any_button_down() { 0 } else { up + 1 };
                    if rf_win::dock::dragkeys::escape_down() || up >= 2 {
                        me.end_pin_drag(false, cx);
                        return false;
                    }
                    true
                });
                if !matches!(go, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn pin_released(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.pin_press_at = None;
        if self.pin_drag.is_some() {
            let (x, y) = self.glass_point(at, cx);
            let now = self.now_ms();
            let slots = pin_slots_from(self.pin_origin(cx), self.pins_n);
            let glass = self.pin_glass_rect(cx);
            if let Some(d) = self.pin_drag.as_mut() {
                d.moved(x, y, glass, &slots, now);
            }
            self.end_pin_drag(true, cx);
        }
    }

    fn end_pin_drag(&mut self, commit: bool, cx: &mut Context<Self>) {
        self.pin_drag_watch = None;
        let Some(drag) = self.pin_drag.take() else { return };
        let now = self.now_ms();
        let slots = pin_slots_from(self.pin_origin(cx), drag.len());
        let done = drag.finish(commit, &slots, now);
        if let reorder::Landing::MovePinned { from, to } = done.drop {
            let mon = self.mon;
            // Defer to avoid re-entrantly borrowing LeftIsland when MiddleIsland::apply calls pins_changed.
            cx.defer(move |cx| {
                if let Some(middle) = super::host::middle_island_on(mon, cx) {
                    middle.update(cx, |m, cx| m.move_left_pin(from, to, cx));
                }
            });
        }
        if done.dur > 0 && done.slides.iter().any(|s| s.from != 0.0) {
            self.pin_settle = Some((done.slides, now + u64::from(done.dur), done.dur));
        }
        cx.notify();
    }

    fn pin_right_down(&mut self, cx: &mut Context<Self>) {
        let carrying = self.pin_drag.is_some();
        self.pin_right.press(carrying);
        if carrying {
            self.end_pin_drag(false, cx);
        }
    }

    /// The launchers' boxes (dock units from the glass's top left corner), after the rest of the row.
    fn pin_boxes(&self) -> Vec<[f32; 4]> {
        let x0 = self.base_width() - plan::SIDE_PAD + PIN_START_GAP;
        let y = (rf_win::dock::layout::SIDE_HEIGHT - PIN) / 2.0;
        (0..self.pins_n).map(|i| [x0 + i as f32 * (PIN + PIN_GAP), y, PIN, PIN]).collect()
    }

    /// The condition in words, when there is weather and the display has room for the line.
    fn condition_text(&self) -> Option<&'static str> {
        self.weather.filter(|_| self.condition_room).and_then(|o| weather_text::code_label(o.code))
    }

    /// Works out whether the display has room for the condition line (told by the host's last layout). True when that changed, so the
    /// island's width has to be reported again.
    fn sync_room(&mut self, cx: &App) -> bool {
        let Some(o) = self.weather else { return false };
        let Some(label) = weather_text::code_label(o.code) else { return false };
        let Some((display, right, middle)) = super::host::weather_room(cx) else { return false };
        let fits = plan::condition_line_fits(display, right, middle, plan::left_width_lines(Some(&o.text()), Some(label)));
        std::mem::replace(&mut self.condition_room, fits) != fits
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    fn sync_hover_grow(&mut self, cx: &App) {
        let grow = cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_magnify != crate::settings::DockMagnify::Off);
        self.button.set_hover_grow(grow, self.now_ms(), crate::settings::animations());
    }

    /// Where the pointer is now relative to the logo (told by the probe in `render` on every mouse move and when the pointer leaves
    /// the window). The toolkit's own hover callback is not used: it reports the pointer as gone on the first mouse move while a
    /// button is down on the element, even one pixel inside it, which would end the press before the button comes up.
    fn logo_pointer(&mut self, inside: bool, cx: &mut Context<Self>) {
        self.sync_hover_grow(cx);
        if inside == self.button.is_hovered() {
            return;
        }
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        if inside {
            self.button.enter(now, animate);
        } else {
            self.button.leave(now, animate);
        }
        cx.notify();
    }

    fn logo_press(&mut self, cx: &mut Context<Self>) {
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.button.press(now, animate);
        cx.notify();
    }

    /// The mouse button came up on the logo (`inside`) or somewhere else after going down on it.
    fn logo_release(&mut self, inside: bool, cx: &mut Context<Self>) {
        if !self.button.is_pressed() {
            return;
        }
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.button.release(now, inside, animate);
        cx.notify();
    }

    /// The Start panel opened or closed (told by `panel.rs`): the logo keeps its plate while it is open, and plays one press and release
    /// when it was opened by the keyboard or the search field.
    pub fn panel_changed(&mut self, open: bool, cx: &mut Context<Self>) {
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.button.panel_changed(open, now, animate);
        cx.notify();
    }

    /// Opens the dock's glass context menu anchored at the current cursor X position.
    fn open_glass_menu(&self, cx: &mut App) {
        let Some((x, _)) = rf_win::dock::panel::cursor() else { return };
        super::island_menu::open(
            super::island_menu::MenuRequest {
                kind: Kind::Left,
                spot: super::island_menu::Spot::Glass,
                mon: self.mon,
                offered: Vec::new(),
                tray: false,
                anchor_x: x as f32,
                glass: self.glass.clone(),
                ime: None,
            },
            cx,
        );
    }

    /// A right click at `at` (the window's logical px): on the island's empty glass (or anywhere on the island with Shift held) it
    /// opens the dock's menu; on the logo or a pinned launcher without Shift it is theirs and does nothing here.
    fn right_click(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        if self.pin_right.row_up() || self.pin_drag.is_some() {
            return;
        }
        // While the glass has grown into the Start panel this row is its bottom row, under the panel's own content: a right click on
        // its empty glass is not a request for the dock's menu.
        if super::grow_host::island_fade(self.mon, Kind::Left, cx).is_some() {
            return;
        }
        if shift {
            self.open_glass_menu(cx);
            return;
        }
        if self.on_glass(at, cx) {
            self.open_glass_menu(cx);
        }
    }

    /// A left press at `at` (the window's logical px), the `clicks`-th press in a row: the second of a double click on the island's empty
    /// glass shows the desktop (again: brings the windows back), as the dock's own menu says beside "Masaüstünü göster" - the gesture
    /// lived only in the right island's strip, so this island's "Çift tık" promised something it never did (issue 1835).
    fn left_down(&mut self, at: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        // While the glass has grown into the Start panel this row is its bottom row, under the panel's own content: a press on its
        // empty glass belongs to the panel, not to the dock.
        if super::grow_host::island_fade(self.mon, Kind::Left, cx).is_some() {
            return;
        }
        if clicks == 2 && self.on_glass(at, cx) {
            crate::shell::keylayer::toggle_show_desktop();
        }
    }

    /// Whether `at` (the window's logical px) is the island's empty glass: not the logo, the field, the weather or a pinned launcher,
    /// whose boxes mirror the row below (`empty.rs::left_controls`; change one, change both). Both the right click that opens the dock's
    /// menu and the left double click that shows the desktop ask this, so they agree on what "the glass" is.
    fn on_glass(&self, at: Point<Pixels>, cx: &App) -> bool {
        let k = super::host::side_size_on(self.mon, cx);
        let [ml, mt, ..] = super::host::insets_on(self.mon, Kind::Left, cx).margins;
        let point = ((f32::from(at.x) - ml) / k, (f32::from(at.y) - mt) / k);
        let vertical = super::host::vertical(cx);
        let point = if vertical { (point.1, point.0) } else { point };
        let controls = if vertical {
            let mut c = super::empty::left_controls_secondary(Search::Button);
            let start = self.wanted_length(cx) - plan::SIDE_PAD - pins_extra(self.pins_n) + PIN_START_GAP;
            c.extend((0..self.pins_n).map(|i| [start + i as f32 * (PIN + PIN_GAP), (rf_win::dock::layout::SIDE_HEIGHT - PIN) / 2.0, PIN, PIN]));
            c
        } else if self.mon.is_home() {
            let mut c = super::empty::left_controls();
            c.extend(self.pin_boxes());
            c
        } else {
            super::empty::left_controls_secondary(self.search)
        };
        super::empty::side_is_empty(self.wanted_length(cx), super::host::side_height_on(self.mon, cx), &controls, point)
    }

    /// Tells the host the width the content needs now. Also while the Start panel is grown out of this island: the row stays as it is
    /// and the panel's field stands at the island's left edge plus a fixed offset, so a weather text that comes in meanwhile only
    /// widens the island's window, and the host's layout works the growth out again for it like for any island (`panel::layout_applied`).
    /// The search setting changed: the island is drawn again and tells the host its new width.
    pub fn search_setting_changed(&mut self, cx: &mut Context<Self>) {
        self.report_width(cx);
        cx.notify();
    }

    fn wanted_length(&self, cx: &App) -> f32 {
        if !super::host::vertical(cx) { return self.width(); }
        let search = plan::shown_search(self.search).is_some();
        2.0 * plan::SIDE_PAD + plan::LOGO
            + if search { plan::LOGO_GAP + plan::SEARCH_BUTTON } else { 0.0 }
            + if self.weather.is_some() { plan::WEATHER_GAP + 36.0 } else { 0.0 }
            + pins_extra(self.pins_n)
    }

    fn report_width(&mut self, cx: &mut Context<Self>) {
        self.sync_room(cx);
        let wanted = self.wanted_length(cx);
        if let Some(w) = width_to_report(self.reported, wanted) {
            // (the host has no dock for this island yet while it is made: a width it did not take is asked for again, issue 2192)
            let taken = super::host::set_width(self.mon, Kind::Left, w, cx);
            self.reported = plan::remembered_width(self.reported, w, taken);
        }
    }

    /// The host's layout may have changed what this island holds (the search field or a button, by the monitor's width): true when it
    /// did, so the width has to be reported again.
    fn sync_content(&mut self, cx: &App) -> bool {
        let search = super::host::content_on(self.mon, cx).search;
        std::mem::replace(&mut self.search, search) != search
    }

    /// The weather's source changed (or is set for the first time): the city, or the switch for the PC's position. With neither, no
    /// weather is shown and no request of any kind is made (Windows' location service is not asked either).
    pub fn set_weather_source(&mut self, city: &str, location: bool, cx: &mut Context<Self>) {
        let city = city.trim().to_string();
        if city == self.city && location == self.location && self.weather_gen != 0 {
            return;
        }
        self.weather_gen += 1;
        self.city = city.clone();
        self.location = location;
        self.weather = None;
        self.report_width(cx);
        cx.notify();
        if city.is_empty() && !location {
            return;
        }
        let generation = self.weather_gen;
        cx.spawn(async move |this, cx| {
            let mut feed = LocatedWeather::new(&city, location);
            let mut failures = 0u32;
            // when the reading on the screen was fetched (see `plan::keeps_last_reading`)
            let mut good_at: Option<Instant> = None;
            loop {
                // Still the city the user wants? Checked before every request, also after the long wait: a city that was cleared or
                // changed while this task slept must not cost one more request.
                if !matches!(this.update(cx, |me, _| me.weather_gen == generation), Ok(true)) {
                    break;
                }
                // the requests block (and so does Windows' answer about the position): a worker thread; the feed comes back with what it holds
                let (back, outcome) = cx
                    .background_executor()
                    .spawn(async move {
                        let o = feed.poll();
                        (feed, o)
                    })
                    .await;
                feed = back;
                failures = if matches!(outcome, Outcome::Failed) { failures + 1 } else { 0 };
                let observation = outcome.observation();
                let keep = plan::keeps_last_reading(location, &outcome, good_at.map(|t| t.elapsed()));
                if observation.is_some() {
                    good_at = Some(Instant::now());
                }
                let alive = this.update(cx, |me, cx| {
                    if me.weather_gen != generation {
                        return false;
                    }
                    // a miss of the position-based weather leaves the last reading (and the island's width) as it is
                    if !keep {
                        me.weather = observation;
                        me.report_width(cx);
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(plan::next_weather_refresh(&outcome, failures)).await;
            }
        })
        .detach();
    }
}

/// The width (logical px) to tell the host, if any: the content's width when it differs from the one told last.
fn width_to_report(reported: f32, wanted: f32) -> Option<f32> {
    ((wanted - reported).abs() > 0.5).then_some(wanted)
}

fn picture_icon(p: WeatherPicture) -> L {
    match p {
        WeatherPicture::Sun => L::Sun,
        WeatherPicture::Moon => L::Moon,
        WeatherPicture::CloudSun => L::CloudSun,
        WeatherPicture::CloudMoon => L::CloudMoon,
        WeatherPicture::Cloud => L::Cloud,
        WeatherPicture::Fog => L::CloudFog,
        WeatherPicture::Drizzle => L::CloudDrizzle,
        WeatherPicture::Rain => L::CloudRain,
        WeatherPicture::Snow => L::CloudSnow,
        WeatherPicture::Thunder => L::CloudLightning,
        WeatherPicture::Hail => L::CloudHail,
    }
}


/// Follows the pointer over the logo's `bounds` for the frame being painted: every mouse move says whether it is inside, and the
/// pointer leaving the window says it is not. Mouse capture while a button is down keeps the moves coming from outside the window.
fn pointer_probe(me: Entity<LeftIsland>, bounds: Bounds<Pixels>, window: &mut Window) {
    let moved = me.clone();
    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Bubble {
            let inside = bounds.contains(&e.position);
            moved.update(cx, |l, cx| l.logo_pointer(inside, cx));
        }
    });
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if phase == DispatchPhase::Bubble {
            me.update(cx, |l, cx| l.logo_pointer(false, cx));
        }
    });
}

/// What a click on the Start button does on `mon`'s dock: our Start panel opens or closes, or (ours switched off) Windows' Start,
/// by the Windows key. The screen's bottom-left corner does the same (`corners.rs`).
pub(super) fn press_start(mon: MonId, cx: &mut App) {
    if own_start(cx) {
        super::panel::toggle_start_on(mon, cx);
    } else {
        rf_win::dock::triggers::start_menu();
    }
}

/// Whether the logo and the search field open our own Start panel (the setting "rustyfiles Başlat menüsünü kullan"; on by default).
fn own_start(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_start)
}

/// The island's small text: the toolkit's own `text_sm` at the default size (so the default dock is exactly what it was, whatever
/// that style's value is), and 14 dock units times the size factor at any other size.
fn text_14<E: Styled>(el: E, k: f32) -> E {
    if k == 1.0 { el.text_sm() } else { el.text_size(px(14. * k)) }
}

impl LeftIsland {
    fn sync_custom_icon(&mut self, path: &str, px_size: u32, cx: &mut Context<Self>) {
        let trimmed = path.trim();
        let px_size = px_size.clamp(24, 256);
        if self.custom_icon_key.0 == trimmed && self.custom_icon_key.1 == px_size {
            return;
        }
        let path_changed = self.custom_icon_key.0 != trimmed;
        self.custom_icon_key = (trimmed.to_string(), px_size);
        self.custom_icon_gen = self.custom_icon_gen.wrapping_add(1);
        let seq = self.custom_icon_gen;
        if trimmed.is_empty() {
            self.custom_icon = None;
            return;
        }
        if path_changed {
            self.custom_icon = None;
        }
        let path_owned = trimmed.to_string();
        cx.spawn(async move |this, cx| {
            let img = cx.background_executor().spawn(async move { start_button::load_custom_icon(&path_owned, px_size) }).await;
            let _ = this.update(cx, |me, cx| {
                if me.custom_icon_gen == seq {
                    me.custom_icon = img;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for LeftIsland {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // only the island whose Start panel is open shows what is typed in it (the others keep their word)
        let typed = (super::host::active(cx) == self.mon).then(|| super::panel::typed_text(cx)).flatten();
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        let pressed = pal.pressed_fill().hsla();
        // (a button held down on the search field: a plate stronger than the hover's, so that the press can be seen)
        let plate = pal.press_plate().hsla();
        let secondary = pal.text_secondary().hsla();

        // the Start button: the plate, the logo's size and whether more frames are needed all come from its states at this moment
        self.sync_hover_grow(cx);
        let now = self.now_ms();
        let frames = self.button.frames(now);
        if self.pin_settle.as_ref().is_some_and(|(_, until, _)| now >= *until) {
            self.pin_settle = None;
        }
        if self.button.moving(now) || self.pin_settle.is_some() || self.pin_drag.as_ref().is_some_and(|d| d.sliding(now)) {
            window.request_animation_frame();
        }
        // a layout that changed the display's room (a monitor, a size) may take the condition line away or give it back: the width is
        // reported again from a task, never from inside this render
        if self.sync_room(cx) | self.sync_content(cx) || (self.wanted_length(cx) - self.reported).abs() > 0.5 {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |me, cx| me.report_width(cx));
            })
            .detach();
        }
        let scale_factor = window.scale_factor();
        // While the panel's glass has grown out of this island (grow_host.rs) the island's own glass is put away and the island paints no
        // fill of its own; the row itself stays exactly as it is (the logo, the weather), except that the search field is the panel's
        // now: the island's window is never activated and cannot take keys, so the panel draws its own field in this place.
        let grown = super::grow_host::island_fade(self.mon, Kind::Left, cx);
        let fallback = fallback && grown.is_none();
        let field_hidden = grown.is_some_and(|g| g.field_hidden);
        // the panel's field widens over the weather's room while the Start panel is open: the weather fades with the glass's motion
        let weather_alpha = grown.map_or(1.0, |g| g.weather);
        if grown.is_some_and(|g| g.moving) {
            window.request_animation_frame();
        }
        // every length below is a dock unit (the default size's logical px) times the side islands' size factor
        let k = super::host::side_size_on(self.mon, cx);
        let me = cx.entity();
        let mon = self.mon;
        let logo_glass = self.glass.clone();
        let vertical = super::host::vertical(cx);
        let start_icon_path = cx.try_global::<crate::settings::Settings>().map(|s| s.dock_start_icon.clone()).unwrap_or_default();
        let icon_px = ((plan::LOGO * k * scale_factor * start_button::OVERSHOOT).ceil() as u32).clamp(24, 256);
        self.sync_custom_icon(&start_icon_path, icon_px, cx);
        let logo_el = if let Some(img) = self.custom_icon.clone() {
            start_button::custom_logo(img, frames, k, scale_factor).into_any_element()
        } else {
            start_button::logo(frames, k, scale_factor, pal.mix, crate::seasonal::on(cx)).into_any_element()
        };
        let logo = div()
            .id("dock-logo")
            .relative()
            .size(px(plan::LOGO * k))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(logo_el)
            .child(canvas(|_, _, _| (), move |bounds, _, window, _| pointer_probe(me, bounds, window)).absolute().size_full())
            .on_mouse_down(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_press(cx)))
            // A right click opens the Start button's own menu of system tools in a standalone pop-up window (issue 156).
            .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, _, cx| {
                // Shift+Right-click anywhere on the island opens the dock's own menu instead of Start's.
                if ev.modifiers.shift {
                    return;
                }
                cx.stop_propagation();
                super::sys_menu::open(mon, logo_glass.clone(), cx);
            })
            .on_mouse_up(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_release(true, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_release(false, cx)))
            // the user's click is the only thing that ever sends the Windows key (and only when our own Start is switched off)
            .on_click(move |_, _, cx| press_start(mon, cx));

        // on a narrow secondary monitor the field is a button: the search picture alone; the setting can make it a button anywhere, or
        // hide it (`plan::shown_search`)
        let shown = plan::shown_search(self.search);
        // (issue 907: "Start only on the main screen" leaves the button off the other screens' docks, the vertical dock aside)
        let show_logo = vertical || self.mon.is_home() || plan::secondary_logo(shown);
        let button = vertical || shown == Some(Search::Button);
        let search = shown.is_some().then(|| h_flex()
            .id("dock-search")
            .when(!vertical && show_logo, |d| d.ml(px(plan::LOGO_GAP * k)))
            .when(vertical, |d| d.mt(px(plan::LOGO_GAP * k)))
            .w(px(if button { plan::SEARCH_BUTTON } else { plan::SEARCH_W } * k))
            .h(px(if button { plan::SEARCH_BUTTON } else { plan::SEARCH_H } * k))
            .when(!button, |d| d.px(px(plan::FIELD_PAD_X * k)).gap(px(plan::FIELD_GAP * k)))
            .items_center()
            .when(button, |d| d.justify_center())
            .rounded_full()
            .bg(pal.field_fill().hsla())
            .relative()
            // the New Year's frost (seasonal.rs)
            .when(crate::seasonal::on(cx), |d| d.child(crate::seasonal::frost(if button { plan::SEARCH_BUTTON } else { plan::SEARCH_H } * k / 2.0, pal.mix < 0.5)))
            // (away: the panel's field stands in its place, same size, same look, with the keyboard; this one keeps its room, so the
            // weather does not move, and takes the press for the panel's field, which lies under this window: the text cursor over it,
            // and a press gives the keyboard to the panel's field and does not close the panel)
            .when(field_hidden, |d| {
                d.opacity(0.0)
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| super::panel::focus_start_field(cx))
                    .on_mouse_down(MouseButton::Right, |ev, window, cx| {
                        cx.stop_propagation();
                        let pos = window.bounds().origin + ev.position;
                        cx.defer(move |cx| super::panel::start_field_context_menu(pos, cx));
                    })
            })
            .when(!field_hidden, |d| d.cursor_pointer().hover(move |s| s.bg(pressed)).active(move |s| s.bg(plate)))
            .child(Icon::new(L::Search).size(px(plan::FIELD_ICON * k)).flex_shrink_0().text_color(secondary))
            // what is being typed in the panel above is shown here too; the panel's own field takes the keys (this window is never
            // activated, so it cannot)
            .when(!button, |d| {
                d.child(match typed {
                    Some(text) => text_14(div().flex_1().min_w_0().truncate(), k).child(text),
                    None => text_14(div(), k).text_color(secondary).child(t!("Ara")),
                })
            })
            .when(!field_hidden, |d| {
                d.on_click(move |_, _, cx| {
                    // (HyperSearch when the setting says so: issue 41)
                    if own_start(cx) && !cx.global::<crate::settings::Settings>().dock_search_hypersearch {
                        super::panel::toggle_start_on(mon, cx);
                    } else {
                        super::actions::open_quick_search();
                    }
                })
                // The search pill is a button (not a text input while Start is closed), so right-clicking it offers an easy
                // target for the dock's context menu without needing to aim at the narrow edge padding.
                .on_mouse_up(MouseButton::Right, cx.listener(|me, _, _, cx| {
                    cx.stop_propagation();
                    me.open_glass_menu(cx);
                }))
            }));

        // the picture at the left of the temperature and, when the display has room, the condition in words under it
        let words = if vertical { None } else { self.condition_text() };
        let weather = self.weather.map(|o| {
            // the text column is exactly as wide as the plan says (the island's width is the sum), whatever the real font makes of the
            // words: a longer one is cut with an ellipsis inside the column and never pushes into the search field
            let column = px(plan::weather_text_width(&o.text(), words) * k);
            let text = match words {
                Some(words) => v_flex()
                    .w(column)
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(text_14(div(), k).line_height(px(17. * k)).child(o.text()))
                    .child(div().text_size(px(11. * k)).line_height(px(14. * k)).text_color(secondary).truncate().child(words))
                    .into_any_element(),
                None => text_14(div(), k).child(o.text()).into_any_element(),
            };
            h_flex()
                .when(!vertical, |d| d.ml(px(plan::WEATHER_GAP * k)).gap(px(plan::WEATHER_TEXT_GAP * k)))
                .when(vertical, |d| d.flex_col().mt(px(plan::WEATHER_GAP * k)).gap(px(2. * k)))
                .items_center()
                .opacity(weather_alpha)
                // (the panel's widened field lies under this part of the island's window: a press here is a press on that field)
                .when(field_hidden, |d| {
                    d.cursor_text()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| super::panel::focus_start_field(cx))
                        .on_mouse_down(MouseButton::Right, |ev, window, cx| {
                            cx.stop_propagation();
                            let pos = window.bounds().origin + ev.position;
                            cx.defer(move |cx| super::panel::start_field_context_menu(pos, cx));
                        })
                })
                .child(Icon::new(picture_icon(plan::weather_picture(o.code, o.is_day))).size(px(plan::WEATHER_ICON * k)).flex_shrink_0().text_color(pal.text().hsla()))
                .child(text)
        });

        // the pinned apps that are not running, as launchers at the island's right end (issue 137): a click starts the app, dragging
        // reorders them in the pin list, and a right click opens the app menu, as on the middle island
        let launchers = (self.mon.is_home() && self.pins_n > 0)
            .then(|| super::host::middle_island_on(self.mon, cx).map(|m| m.read(cx).left_pins(24.0 * k * scale_factor)))
            .flatten()
            .filter(|p| !p.is_empty())
            .map(|pins| {
                let hover = pal.hover_fill().hsla();
                let origin = self.pin_origin(cx);
                let slots = pin_slots_from(origin, pins.len());
                let drag = self.pin_drag.as_ref().filter(|d| d.len() == pins.len());
                let settle = self.pin_settle.as_ref().filter(|(s, _, _)| s.len() == pins.len());
                let dragging = drag.is_some();
                let row_len = pins_row_len(pins.len());
                // (the Start panel's field stops before the launchers, so they keep their place and take clicks while it is open:
                // only the weather fades into the room the field takes)
                let mut cells: Vec<AnyElement> = Vec::with_capacity(pins.len());
                let mut held_cell: Option<AnyElement> = None;
                for (i, (app, picture, wants)) in pins.into_iter().enumerate() {
                    let held = drag.is_some_and(|d| d.ix == i);
                    let drawn_x = match drag {
                        Some(d) => if held { d.held_x(&slots, now) } else { d.item_x(i, &slots, now) },
                        None => slots[i].0 + settle.map_or(0.0, |(s, _, dur)| s[i].offset(now, *dur)),
                    };
                    let pos = (drawn_x - origin) * k;
                    let glass = self.glass.clone();
                    let (for_click, for_menu, menu_pic) = (app.clone(), app.clone(), picture.clone());
                    let face: AnyElement = match picture {
                        Some(im) => gpui_kit::img(im).size(px(24. * k)).into_any_element(),
                        None => text_14(div(), k).child(plan::initial(&app.name)).into_any_element(),
                    };
                    let icon_box = div()
                        .relative()
                        .size(px(24. * k))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(face)
                        .when(wants, |d| {
                            let r = 7.5 * k;
                            d.child(
                                div()
                                    .absolute()
                                    .top(px(-1. * k))
                                    .right(px(-1. * k))
                                    .size(px(r))
                                    .rounded_full()
                                    .bg(super::look::attention_dot().hsla())
                                    .border(px((1. * k).max(1.0)))
                                    .border_color(gpui::hsla(0., 0., 1., 0.9)),
                            )
                        });
                    let cell = div()
                        .id(("dock-left-pin", i))
                        .absolute()
                        .when(!vertical, |d| d.left(px(pos)).top(px(0.)))
                        .when(vertical, |d| d.top(px(pos)).left(px(0.)))
                        .size(px(PIN * k))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(8. * k))
                        .cursor_pointer()
                        .when(held, |d| d.opacity(reorder::LIFT_OPACITY))
                        .when(!dragging, |d| d.hover(move |s| s.bg(hover)).active(move |s| s.bg(plate)))
                        .child(icon_box)
                        .on_mouse_down(MouseButton::Left, cx.listener(move |me, ev: &MouseDownEvent, _, cx| me.pin_pressed(i, ev.position, cx)))
                        .on_click(cx.listener(move |me, _, _, _| {
                            if std::mem::take(&mut me.pin_swallow_click) {
                                return;
                            }
                            super::actions::click_app_reporting(&for_click, rf_win::dock::foreground_root(), |_| {});
                        }))
                        .on_mouse_up(MouseButton::Right, cx.listener(move |me, ev: &MouseUpEvent, window, cx| {
                            if ev.modifiers.shift || me.pin_right.icon_up() || me.pin_drag.is_some() {
                                return;
                            }
                            cx.stop_propagation();
                            let anchor_x = if super::host::vertical(cx) { (f32::from(window.bounds().origin.y) + f32::from(ev.position.y)) * window.scale_factor() } else { (f32::from(window.bounds().origin.x) + f32::from(ev.position.x)) * window.scale_factor() };
                            super::app_menu::open(super::app_menu::MenuRequest { app: for_menu.clone(), icon: menu_pic.clone(), anchor_x, glass: glass.clone() }, cx);
                        }))
                        .into_any_element();
                    if held {
                        held_cell = Some(cell);
                    } else {
                        cells.push(cell);
                    }
                }
                cells.extend(held_cell);
                div()
                    .relative()
                    .flex_shrink_0()
                    .when(!vertical, |d| d.ml(px(PIN_START_GAP * k)).w(px(row_len * k)).h(px(PIN * k)))
                    .when(vertical, |d| d.mt(px(PIN_START_GAP * k)).w(px(PIN * k)).h(px(row_len * k)))
                    .children(cells)
            });

        // the New Year's snow on the island's glass (seasonal.rs; the box is exactly the glass), none while the merged bar has it
        let snow = (crate::seasonal::on(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(self.mon, cx)).then(|| crate::seasonal::snow_cap(None, rf_win::dock::layout::radius() * k, pal.mix < 0.5));
        super::host::island_box(pal, fallback, k)
            .children(snow)
            .on_mouse_move(cx.listener(|me, ev: &MouseMoveEvent, _, cx| me.pin_drag_pointer(ev, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|me, _, _, cx| me.pin_right_down(cx)))
            // a right click on the glass between and around the controls (or Shift+Right-click anywhere on the island): dock menu
            // (the controls are told from the glass by their boxes, `empty.rs::left_controls`, which mirror the row below: padding,
            // logo, gap, field; change one, change both)
            .on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.right_click(ev.position, ev.modifiers.shift, cx)))
            // a double click on the same glass shows the desktop (again: brings the windows back), as the island's menu says
            .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| me.left_down(ev.position, ev.click_count, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.pin_released(ev.position, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.pin_released(ev.position, cx)))
            .child(h_flex().size_full().when(!vertical, |d| d.px(px(plan::SIDE_PAD * k))).when(vertical, |d| d.flex_col().py(px(plan::SIDE_PAD * k))).items_center().when(show_logo, |d| d.child(logo)).children(search).children(weather).children(launchers))
    }
}

#[cfg(test)]
mod tests {
    use super::{WeatherPicture, picture_icon, width_to_report};

    /// The width is told whenever the content needs a different one, also while the Start panel is grown out of the island: the row stays
    /// as it is and nothing of the panel stands under the island's window any more (the gear and the power button moved to the header).
    #[test]
    fn the_islands_width_is_told_when_it_changes_by_half_a_pixel_or_more() {
        assert_eq!(width_to_report(330.0, 372.0), Some(372.0));
        assert_eq!(width_to_report(330.0, 330.2), None, "a change below half a pixel is no change");
        assert_eq!(width_to_report(372.0, 330.0), Some(330.0));
    }

    #[test]
    fn left_launcher_slots_match_row_geometry() {
        let slots = super::pin_slots_from(280.0, 3);
        assert_eq!(slots, vec![(280.0, 32.0), (316.0, 32.0), (352.0, 32.0)]);
        assert_eq!(super::pins_row_len(0), 0.0);
        assert_eq!(super::pins_row_len(3), 3.0 * 32.0 + 2.0 * 4.0);
        assert_eq!(super::pins_extra(3), super::PIN_START_GAP + super::pins_row_len(3));
    }

    #[test]
    fn different_conditions_get_different_pictures() {
        use WeatherPicture::*;
        let all = [Sun, Moon, CloudSun, CloudMoon, Cloud, Fog, Drizzle, Rain, Snow, Thunder, Hail];
        let icons: std::collections::HashSet<_> = all.iter().map(|p| format!("{:?}", picture_icon(*p))).collect();
        assert_eq!(icons.len(), all.len(), "two conditions share a picture");
    }
}
