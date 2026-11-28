//! The call overlay: who is in the call and who is speaking, in a small see-through
//! window that stays on top of games and other apps and lets clicks pass through.
//! It is its own window, not drawn into the game, so it works with any game that runs
//! in a window or borderless full screen (not in exclusive full screen), and no
//! anti-cheat sees RustTalk touch the game. Windows and Linux for now.
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

use eframe::egui::{
    self, Align, Layout, Pos2, Rect, RichText, Sense, Ui, UiBuilder, Vec2, ViewportBuilder,
    ViewportClass, ViewportId, WindowLevel, pos2, vec2,
};
use rusttalk_core::client::voice::VoiceStatus;
use serde::{Deserialize, Serialize};

use super::{server_mute_mark, sound_badges, sound_mark};
use crate::{
    home::Home,
    server::{Directory, Id},
    ui,
};

const WIDTH: f32 = 240.0;
const ROW: f32 = 32.0;
const FACE: f32 = 24.0;
/// The channel name above the people.
const HEADER: f32 = 24.0;
/// Room from the screen's edge.
const MARGIN: f32 = 16.0;
/// More people than this show as "+N more", so the overlay stays small.
const MAX_ROWS: usize = 8;

/// Which corner of the screen the overlay sits in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => t!("overlay.top_left"),
            Corner::TopRight => t!("overlay.top_right"),
            Corner::BottomLeft => t!("overlay.bottom_left"),
            Corner::BottomRight => t!("overlay.bottom_right"),
        }
    }
}

/// The lines `rows` people take: up to `MAX_ROWS`, then one "+N more".
fn lines(rows: usize) -> usize {
    rows.min(MAX_ROWS) + usize::from(rows > MAX_ROWS)
}

/// The height of the header and `rows` people.
fn height(rows: usize) -> f32 {
    HEADER + lines(rows) as f32 * ROW
}

/// Where a window of `size` goes in `corner` of a screen of `screen` size. The screen
/// is taken to start at the desktop's origin: the main screen, where games usually run.
fn position(corner: Corner, screen: Vec2, size: Vec2) -> Pos2 {
    let right = (screen.x - size.x - MARGIN).max(0.0);
    let bottom = (screen.y - size.y - MARGIN).max(0.0);
    match corner {
        Corner::TopLeft => pos2(MARGIN, MARGIN),
        Corner::TopRight => pos2(right, MARGIN),
        Corner::BottomLeft => pos2(MARGIN, bottom),
        Corner::BottomRight => pos2(right, bottom),
    }
}

/// One person in the overlay.
struct Row {
    person: Id,
    name: String,
    speaking: bool,
    status: VoiceStatus,
    server_muted: bool,
}

/// Show the overlay while in a call with it turned on; called once per frame.
pub fn show(ctx: &egui::Context, home: &Home) {
    let settings = home.voice.audio.snapshot();
    if !settings.overlay {
        return;
    }
    let Some(call) = &home.voice.call else {
        return;
    };
    let Some(server) = home.servers.iter().find(|s| s.address == call.server) else {
        return;
    };
    let peers = server
        .voice
        .get(&call.channel)
        .map_or(&[][..], Vec::as_slice);
    let rows: Vec<Row> = peers
        .iter()
        .map(|peer| {
            let me = peer.person == server.dir.me;
            Row {
                person: peer.person,
                name: peer.name(server),
                speaking: home.voice.speaking(server, &call.channel, &peer.person),
                status: if me {
                    VoiceStatus {
                        muted: home.voice.audio.display_muted(),
                        deafened: home.voice.audio.deafened(),
                    }
                } else {
                    peer.status
                },
                server_muted: server.voice_muted(&peer.person),
            }
        })
        .collect();
    let channel = server
        .chat_title(&call.channel)
        .map(|(name, _)| name)
        .unwrap_or_default();
    // Sized for everyone even when only talkers show, so it doesn't resize each time
    // someone starts or stops talking.
    let size = vec2(WIDTH, height(rows.len()));
    let bottom = matches!(
        settings.overlay_corner,
        Corner::BottomLeft | Corner::BottomRight
    );
    let talking_only = settings.overlay_talking_only;
    let screen = ctx
        .input(|i| i.viewport().monitor_size)
        .unwrap_or(vec2(1920.0, 1080.0));
    let builder = ViewportBuilder::default()
        .with_title(t!("overlay.title"))
        .with_app_id("rusttalk-overlay")
        .with_inner_size(size)
        .with_position(position(settings.overlay_corner, screen, size))
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_taskbar(false)
        .with_active(false)
        .with_window_level(WindowLevel::AlwaysOnTop)
        .with_mouse_passthrough(true);
    let dir = &server.dir;
    ctx.show_viewport_immediate(
        ViewportId::from_hash_of("rusttalk call overlay"),
        builder,
        |ui, class| {
            // Without real windows it would cover the app itself: leave it out.
            if class == ViewportClass::EmbeddedWindow {
                return;
            }
            draw(ui, dir, &channel, &rows, talking_only, bottom);
        },
    );
    #[cfg(windows)]
    keep_on_top(ctx);
}

/// Windows keeps the window that was made topmost last on top. Games that make their
/// own window topmost, or apps that take focus, can so end up above the overlay: put it
/// back on top of every topmost window once a second, without taking focus, and clear
/// its frame and background again (`no_frame`). Exclusive full screen still hides it;
/// only drawing inside the game could beat that.
#[cfg(windows)]
fn keep_on_top(ctx: &egui::Context) {
    use windows::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextW, GetWindowThreadProcessId, HWND_TOPMOST, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
        },
    };

    /// The overlay's window: ours, with the overlay's title.
    struct Search {
        pid: u32,
        title: Vec<u16>,
        found: Option<HWND>,
    }

    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> windows::core::BOOL {
        // SAFETY: `search` points at the `Search` below, alive for the whole EnumWindows call.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut pid = 0;
        // SAFETY: `hwnd` comes from EnumWindows and `pid` outlives the call.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == search.pid {
            let mut text = [0u16; 64];
            // SAFETY: as above; the buffer's length is passed with it.
            let len = unsafe { GetWindowTextW(hwnd, &mut text) };
            if text.get(..usize::try_from(len).unwrap_or(0)) == Some(search.title.as_slice()) {
                search.found = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }

    let now = ctx.input(|i| i.time);
    let last = egui::Id::unique("call overlay raised");
    if ctx
        .data(|d| d.get_temp::<f64>(last))
        .is_some_and(|at| now - at < 1.0)
    {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(last, now));
    let mut search = Search {
        pid: std::process::id(),
        title: t!("overlay.title").encode_utf16().collect(),
        found: None,
    };
    // Stopping at the overlay makes EnumWindows report an error: nothing to handle.
    // SAFETY: `each` reads `search` only during this call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut search as isize)) };
    if let Some(hwnd) = search.found {
        // SAFETY: `hwnd` is our own window, found just now on this thread.
        let frame = unsafe { no_frame(hwnd) };
        let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        if frame {
            flags |= SWP_FRAMECHANGED;
        }
        // SAFETY: as above.
        if let Err(error) = unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) } {
            tracing::debug!(%error, "could not raise the call overlay");
        }
    }
}

/// Clears what Windows draws around and under the overlay's own picture. winit gives
/// an undecorated window a hidden title bar, which Windows 11 still edges with a line,
/// a border and rounded corners: make it a plain pop-up without them. Click-through
/// makes it a layered window whose old-style backing surface is never painted and shows
/// leftovers under the see-through parts: paint it black and make black invisible there.
/// The overlay never draws pure black. Returns whether the frame had to be changed.
///
/// # Safety
/// `hwnd` must be a live window of this process.
#[cfg(windows)]
unsafe fn no_frame(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::{
        Foundation::{COLORREF, RECT},
        Graphics::{
            Dwm::{
                DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_DONOTROUND, DwmSetWindowAttribute,
            },
            Gdi::{BLACK_BRUSH, FillRect, GetStockObject, GetWindowDC, HBRUSH, ReleaseDC},
        },
        UI::WindowsAndMessaging::{
            GWL_STYLE, GetWindowLongPtrW, GetWindowRect, LWA_COLORKEY, SetLayeredWindowAttributes,
            SetWindowLongPtrW, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
            WS_THICKFRAME,
        },
    };
    let frame = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0;
    // SAFETY (whole body): `hwnd` is live and ours; every pointer passed points at a local
    // that outlives its call.
    unsafe {
        // Window styles fit in 32 bits; the cast keeps them.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let framed = style & frame != 0;
        if framed {
            SetWindowLongPtrW(hwnd, GWL_STYLE, ((style & !frame) | WS_POPUP.0) as isize);
        }
        let none = DWMWA_COLOR_NONE;
        let corners = DWMWCP_DONOTROUND;
        // Older Windows has neither setting and has no border or corners to remove.
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const none).cast(),
            size_of_val(&none) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corners).cast(),
            size_of_val(&corners) as u32,
        );
        // The whole window: winit keeps a 1-pixel strip above the client area, which
        // Windows paints white.
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            let size = RECT {
                right: rect.right - rect.left,
                bottom: rect.bottom - rect.top,
                ..RECT::default()
            };
            let dc = GetWindowDC(Some(hwnd));
            if !dc.is_invalid() {
                FillRect(dc, &size, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                ReleaseDC(Some(hwnd), dc);
            }
        }
        if let Err(error) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_COLORKEY) {
            tracing::debug!(%error, "could not clear the call overlay's background");
        }
        framed
    }
}

/// How a pill looks: the channel name, someone quiet, or someone talking.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Header,
    Quiet,
    Talking,
}

/// The channel name, then the people (only those talking, if asked), stacked toward
/// the screen's edge: down from the top, or up from the bottom.
fn draw(
    ui: &mut Ui,
    dir: &Directory,
    channel: &str,
    rows: &[Row],
    talking_only: bool,
    bottom: bool,
) {
    let shown: Vec<&Row> = rows
        .iter()
        .filter(|row| !talking_only || row.speaking)
        .collect();
    let area = ui.max_rect();
    let total = HEADER + lines(shown.len()) as f32 * ROW;
    let mut top = if bottom {
        area.bottom() - total
    } else {
        area.top()
    };
    let at =
        |top: f32, height: f32| Rect::from_min_size(pos2(area.left(), top), vec2(WIDTH, height));
    let c = ui::colors(ui);
    pill(ui, at(top, HEADER), Look::Header, |ui| {
        let text = format!("🔊 {channel}");
        ui.add(
            egui::Label::new(RichText::new(text).size(ui::TEXT_CAPTION).color(c.muted))
                .truncate()
                .selectable(false),
        );
    });
    top += HEADER;
    for row in shown.iter().take(MAX_ROWS) {
        person(ui, dir, row, at(top, ROW));
        top += ROW;
    }
    if shown.len() > MAX_ROWS {
        let text = t!("overlay.more", count = shown.len() - MAX_ROWS);
        pill(ui, at(top, ROW), Look::Quiet, |ui| {
            ui.label(RichText::new(text).size(ui::TEXT_SMALL).color(c.muted));
        });
    }
}

/// A face, name and sound marks on a pill as wide as they need.
fn person(ui: &mut Ui, dir: &Directory, row: &Row, rect: Rect) {
    let look = if row.speaking {
        Look::Talking
    } else {
        Look::Quiet
    };
    pill(ui, rect, look, |ui| {
        crate::home::face_speaking(ui, dir, &row.person, &row.name, FACE, false, row.speaking);
        let c = ui::colors(ui);
        let name = RichText::new(&row.name).size(ui::TEXT_SMALL);
        let name = if row.speaking {
            name.color(c.strong).strong()
        } else {
            name.color(c.text)
        };
        ui.add(egui::Label::new(name).truncate().selectable(false));
        let own = VoiceStatus {
            muted: row.status.muted && !row.server_muted,
            ..row.status
        };
        for (glyph, tip) in sound_badges(own) {
            sound_mark(ui, glyph, tip);
        }
        if row.server_muted {
            server_mute_mark(ui);
        }
    });
}

/// Lays out `content` in a row inside `rect`, then backs it with a pill only as wide as
/// what it holds, so the game shows around it. Pills use the theme's side colour, partly
/// see-through: quiet people fade back and the header more so; whoever talks gets an
/// accent tint and edge, so they stand out at a glance.
fn pill(ui: &mut Ui, rect: Rect, look: Look, content: impl FnOnce(&mut Ui)) {
    let inner = rect.shrink2(vec2(0.0, 2.0));
    let background = ui.painter().add(egui::Shape::Noop);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner.shrink2(vec2(ui::SPACE_S, 0.0)))
            .layout(Layout::left_to_right(Align::Center))
            .sense(Sense::hover()),
    );
    child.spacing_mut().item_spacing.x = ui::SPACE_S;
    content(&mut child);
    let used = child.min_rect();
    let width = (used.right() - inner.left() + ui::SPACE_S).min(inner.width());
    let back = Rect::from_min_size(inner.min, vec2(width, inner.height()));
    let c = ui::colors(ui);
    let accent = ui::accent(ui).base;
    let (fill, edge) = match look {
        Look::Header => (c.side.gamma_multiply(0.55), egui::Stroke::NONE),
        Look::Quiet => (
            c.side.gamma_multiply(0.62),
            egui::Stroke::new(1.0, c.border.gamma_multiply(0.5)),
        ),
        Look::Talking => (
            c.side.lerp_to_gamma(accent, 0.22).gamma_multiply(0.9),
            egui::Stroke::new(1.5, accent),
        ),
    };
    ui.painter().set(
        background,
        egui::Shape::Rect(egui::epaint::RectShape::new(
            back,
            inner.height() / 2.0,
            fill,
            edge,
            egui::StrokeKind::Inside,
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_keep_the_margin() {
        let screen = vec2(1920.0, 1080.0);
        let size = vec2(WIDTH, height(3));
        assert_eq!(
            position(Corner::TopLeft, screen, size),
            pos2(MARGIN, MARGIN)
        );
        let br = position(Corner::BottomRight, screen, size);
        assert_eq!(br + size + Vec2::splat(MARGIN), pos2(1920.0, 1080.0));
        // A screen smaller than the overlay keeps it on screen.
        assert_eq!(
            position(Corner::BottomRight, vec2(100.0, 50.0), size),
            pos2(0.0, 0.0)
        );
    }

    #[test]
    fn long_calls_are_cut_short() {
        assert_eq!(height(0), HEADER);
        assert_eq!(height(2), HEADER + 2.0 * ROW);
        assert_eq!(height(MAX_ROWS), HEADER + MAX_ROWS as f32 * ROW);
        // The rest fold into one "+N more" line.
        assert_eq!(height(50), HEADER + (MAX_ROWS + 1) as f32 * ROW);
    }

    /// Example people: one talking, one muted, one deafened, one quiet.
    fn example() -> Vec<Row> {
        let row = |n: u8, name: &str, speaking, muted, deafened| Row {
            person: [n; 32],
            name: name.into(),
            speaking,
            status: VoiceStatus { muted, deafened },
            server_muted: false,
        };
        vec![
            row(1, "Olive", false, false, false),
            row(2, "Mitglied bb10", true, false, false),
            row(3, "Sam", false, true, false),
            row(4, "Alex Quietfield", false, true, true),
        ]
    }

    /// Draws the overlay with `example()` over a stand-in for a game, in a dark or light
    /// theme. With `RUSTTALK_OVERLAY_SCREENSHOTS` set to a folder, saves each as a PNG
    /// there, so the look can be checked without a call or a game:
    /// `RUSTTALK_OVERLAY_SCREENSHOTS=shots cargo test -p rusttalk-client game_overlay`.
    #[test]
    fn overlay_draws_everyone_or_only_who_talks() {
        use egui_kittest::{Harness, kittest::Queryable};
        let rows = example();
        for (dark, talking_only) in [(true, false), (false, false), (true, true), (false, true)] {
            let size = vec2(WIDTH, height(rows.len())) + Vec2::splat(2.0 * MARGIN);
            // Draws nothing until the app's fonts and theme are installed.
            let mut h = Harness::builder().with_size(size).build_ui_state(
                |ui, ready: &mut bool| {
                    if !*ready {
                        return;
                    }
                    // A bright, busy background like a game's, to show what shows through.
                    let all = ui.max_rect();
                    for (i, color) in [
                        egui::Color32::from_rgb(0x1e, 0x5b, 0xb8),
                        egui::Color32::from_rgb(0x6a, 0x2f, 0x9e),
                        egui::Color32::from_rgb(0xd9, 0x8a, 0x2b),
                        egui::Color32::from_rgb(0x2e, 0x8b, 0x57),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let band = all.height() / 4.0;
                        let top = all.top() + i as f32 * band;
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                pos2(all.left(), top),
                                pos2(all.right(), top + band),
                            ),
                            0.0,
                            color,
                        );
                    }
                    let area = Rect::from_min_size(
                        all.min + Vec2::splat(MARGIN),
                        size - Vec2::splat(2.0 * MARGIN),
                    );
                    let mut overlay = ui.new_child(UiBuilder::new().max_rect(area));
                    draw(
                        &mut overlay,
                        &Directory::default(),
                        "Squad voice",
                        &rows,
                        talking_only,
                        false,
                    );
                },
                false,
            );
            ui::install(&h.ctx);
            ui::apply(
                &h.ctx,
                ui::Appearance {
                    mode: if dark {
                        ui::Mode::Dark
                    } else {
                        ui::Mode::Light
                    },
                    ..Default::default()
                },
            );
            *h.state_mut() = true;
            h.run_steps(3);
            assert!(h.query_by_label_contains("Squad voice").is_some());
            assert!(h.query_by_label("Mitglied bb10").is_some());
            assert_eq!(h.query_by_label("Olive").is_some(), !talking_only);
            if let Ok(dir) = std::env::var("RUSTTALK_OVERLAY_SCREENSHOTS") {
                std::fs::create_dir_all(&dir).unwrap();
                let theme = if dark { "dark" } else { "light" };
                let who = if talking_only {
                    "talking-only"
                } else {
                    "everyone"
                };
                h.render()
                    .unwrap()
                    .save(format!("{dir}/overlay-{theme}-{who}.png"))
                    .unwrap();
            }
        }
    }
}
