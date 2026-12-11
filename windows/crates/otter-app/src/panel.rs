//! The panel that opens when the tray icon is clicked.
//!
//! It mirrors the Linux plasmoid: a row of live readings on top, a row of
//! controls underneath.
//!
//! Everything is painted by hand rather than built out of themed controls.
//! This machine runs a Windows 10 IoT Enterprise LTSC image, so the common
//! controls are the old ones: the application manifest that would bring in
//! comctl32 v6 cannot be embedded without `rc.exe`, and `uxtheme.dll` here
//! does not export `SetPreferredAppMode`, so there is no way to ask the old
//! controls to be dark. The cards, the chips and the buttons are therefore
//! drawn here, with GDI+ for the rounded corners and GDI for the text.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use otter_core::model::{
    BoostMode, Epp, PowerLimits, Profile, Snapshot, TemperatureLimits,
};
use otter_core::proto::Capabilities;
use otter_core::settings::PanelText;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateRoundRectRgn,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetSysColorBrush,
    GetTextExtentPoint32W, InvalidateRect, ReleaseDC, PAINTSTRUCT, SelectObject, SetBkMode,
    SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_BTNFACE,
    DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, HDC, HFONT, OUT_DEFAULT_PRECIS, SRCCOPY, TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdiplusStartup, GdiplusStartupInput, GdipAddPathArc, GdipClosePathFigures,
    GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush,
    GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawEllipse, GdipDrawPath,
    GdipFillEllipse, GdipFillPath, GdipSetSmoothingMode, GpGraphics, GpPath, GpPen, GpSolidFill,
    SmoothingModeAntiAlias, Status, UnitPixel,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE, VK_DOWN, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, LoadCursorW, RegisterClassExW, SetCursor,
    SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_ARROW, IDC_HAND, SET_WINDOW_POS_FLAGS,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW, WS_CLIPCHILDREN, WS_POPUP,
};

use crate::Work;

/// The panel's window class.
const CLASS_NAME: &str = "OtterPowerPanel";

/// The size of the panel.
pub const WIDTH: i32 = 1080;
pub const HEIGHT: i32 = 528;

/// The message the shell sends when the mouse leaves the panel.
///
/// The `windows` crate keeps this one in `Win32::UI::Controls`, which would
/// mean asking for a whole feature library for one number.
const WM_MOUSELEAVE: u32 = 0x02A3;

// ---------------------------------------------------------------------------
// The shape of the panel.
//
// The readings sit in four cards along the top, the choices in two rows of
// three cards below them, and the notes and the buttons along the bottom.
// ---------------------------------------------------------------------------

/// The space left at the edge of the panel.
const MARGIN: i32 = 16;
/// The top of the reading cards.
const READINGS_TOP: i32 = 70;
/// The height of a reading card.
const READING_CARD_HEIGHT: i32 = 144;
/// The space between two reading cards.
const READING_GAP: i32 = 12;
/// The top of the first row of choice cards.
const CONTROLS_TOP: i32 = 226;
/// The height of a choice card.
const CONTROL_CARD_HEIGHT: i32 = 100;
/// The space between two rows of choice cards.
const CONTROL_ROW_GAP: i32 = 12;
/// The width of a choice card.
const CONTROL_CARD_WIDTH: i32 = 340;
/// The space between two choice cards.
const CONTROL_CARD_GAP: i32 = 14;
/// The top of the notes.
const NOTES_TOP: i32 = 450;
/// The height of the notes.
const NOTES_HEIGHT: i32 = 62;
/// The height of a chip.
const CHIP_HEIGHT: i32 = 24;
/// The space between two chips.
const CHIP_GAP: i32 = 6;
/// The rounding of a chip. Small, like a button: this is driven by a mouse.
const CHIP_RADIUS: i32 = 6;
/// The room the radio mark takes in a chip.
const CHIP_MARK: i32 = 21;
/// The room the text of a chip takes on the right.
const CHIP_RIGHT: i32 = 8;
/// The rounding of a card.
const CARD_RADIUS: i32 = 8;

// ---------------------------------------------------------------------------
// The colours, as 0xRRGGBB.
// ---------------------------------------------------------------------------

/// The panel itself.
const COLOUR_WINDOW: u32 = 0x20_2020;
/// A card.
const COLOUR_CARD: u32 = 0x2B_2B2B;
/// The line around a card.
const COLOUR_CARD_EDGE: u32 = 0x3A_3A3A;
/// The text.
const COLOUR_TEXT: u32 = 0xE5_E5E5;
/// The text of a heading.
const COLOUR_TEXT_MID: u32 = 0xC5_C5C5;
/// The text of a caption.
const COLOUR_TEXT_DIM: u32 = 0x96_9696;
/// The text of a quiet line.
const COLOUR_TEXT_FAINT: u32 = 0x7E_7E7E;
/// The accent, which is the colour of the system.
const COLOUR_ACCENT: u32 = 0x4C_C2FF;
/// The inside of a chip that is set.
const COLOUR_ACCENT_FILL: u32 = 0x1B_3A4D;
/// The inside of a chip that is set and under the mouse.
const COLOUR_ACCENT_FILL_HOVER: u32 = 0x24_4A_61;
/// The inside of a chip that is not set.
const COLOUR_CHIP: u32 = 0x33_3333;
/// The inside of a chip that is not set and under the mouse.
const COLOUR_CHIP_HOVER: u32 = 0x3D_3D3D;
/// The line around a chip that is not set.
const COLOUR_CHIP_EDGE: u32 = 0x48_4848;
/// The line around a chip that is not set and under the mouse.
const COLOUR_CHIP_EDGE_HOVER: u32 = 0x5E_5E5E;
/// The mark of a chip that is not set.
const COLOUR_MARK: u32 = 0x7A_7A7A;
/// A warning.
const COLOUR_AMBER: u32 = 0xE3_B341;
/// Something that is wrong.
const COLOUR_RED: u32 = 0xFF_6B6B;
/// The main button.
const COLOUR_PRIMARY: u32 = 0x00_5FB8;
/// The main button under the mouse.
const COLOUR_PRIMARY_HOVER: u32 = 0x00_78D4;
/// The other buttons.
const COLOUR_SECONDARY: u32 = 0x2F_2F2F;
/// The other buttons under the mouse.
const COLOUR_SECONDARY_HOVER: u32 = 0x3A_3A3A;

/// The pointer to the one live panel, so the window procedure can find it.
static PANEL: AtomicPtr<Panel> = AtomicPtr::new(std::ptr::null_mut());

/// The token GDI+ needs, once the first panel has been made.
static GDI_TOKEN: AtomicPtr<usize> = AtomicPtr::new(std::ptr::null_mut());

/// How serious a reading is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Severity {
    #[default]
    Normal,
    Amber,
    Red,
}

/// Which font a piece of text is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Font {
    Title,
    Heading,
    Body,
    Value,
    Small,
}

/// How a piece of text sits in its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Right,
    Centre,
}

/// The thing a chip or a button is, when it can be clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Profile(usize),
    Epp(usize),
    Pl1(usize),
    /// The burst: zero is "no burst", the rest are the windows.
    Burst(usize),
    /// How eagerly the processor uses its boost.
    BoostMode(usize),
    PanelText(usize),
    Refresh,
    Reapply,
}

/// What the burst is set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BurstChoice {
    /// No burst: the processor's boost is switched off.
    Off,
    /// A burst window, in seconds.
    Window(u32),
}

/// One thing to draw.
struct Widget {
    rect: RECT,
    kind: WidgetKind,
    /// What this widget is, when it can be clicked.
    choice: Option<Choice>,
}

/// What a widget looks like.
enum WidgetKind {
    /// A rounded rectangle.
    Panel {
        fill: u32,
        edge: u32,
    },
    /// A piece of text.
    Text {
        text: String,
        font: Font,
        colour: u32,
        align: Align,
    },
    /// A choice: a pill with a mark in it.
    Chip {
        text: String,
        checked: bool,
    },
    /// A button.
    Button {
        text: String,
        primary: bool,
    },
}

/// One card of choices.
struct Group {
    title: &'static str,
    /// A line at the right-hand end of the title.
    ///
    /// The boost mode has seven names that are too long for the chips, so the
    /// name of the mode that is set is shown here instead.
    caption: Option<String>,
    items: Vec<GroupItem>,
}

/// One chip of a card.
struct GroupItem {
    text: String,
    checked: bool,
    choice: Choice,
}

/// What the panel shows, once the pending choices have been taken into account.
struct Shown {
    profile: Option<Profile>,
    epp: Option<Epp>,
    pl1: u32,
    burst: BurstChoice,
    boost_mode: Option<BoostMode>,
    panel_text: PanelText,
}

/// The fonts the panel draws with.
struct Fonts {
    title: HFONT,
    heading: HFONT,
    body: HFONT,
    value: HFONT,
    small: HFONT,
}

impl Fonts {
    fn get(&self, font: Font) -> HFONT {
        match font {
            Font::Title => self.title,
            Font::Heading => self.heading,
            Font::Body => self.body,
            Font::Value => self.value,
            Font::Small => self.small,
        }
    }
}

/// The choices the user has made that the machine has not caught up with yet.
///
/// A reading can be on its way while the user clicks, and it still shows the
/// old value. These are the choices that have been made but are not in the
/// readings yet, so that a refresh does not undo the click.
#[derive(Debug, Clone, Copy, Default)]
struct Pending {
    profile: Option<Profile>,
    epp: Option<Epp>,
    pl1: Option<u32>,
    burst: Option<BurstChoice>,
    boost_mode: Option<BoostMode>,
}

/// A change that did not work.
///
/// The panel keeps showing a choice until the machine agrees with it, so a
/// choice that was refused has to be taken back; otherwise the panel would
/// show something the machine is not doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    Profile,
    Epp,
    Limits,
    BoostMode,
}

/// What the panel is waiting for, when it says that it is busy.
///
/// The two are kept apart because the readings are read again every couple of
/// seconds, and a reading that has finished must not stop the panel saying
/// that it is writing a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    /// The machine is being read again.
    Reading,
    /// A setting is being written.
    Writing,
}

/// The panel window.
pub struct Panel {
    pub hwnd: HWND,
    /// Everything that is to be drawn.
    widgets: Vec<Widget>,
    /// The notes that go along the bottom.
    notes: String,
    /// The fonts.
    fonts: Fonts,
    /// The mouse is over this.
    hover: Option<Choice>,
    /// The mouse is down on this.
    pressed: Option<Choice>,
    /// The keyboard is on this.
    focus: Option<Choice>,
    /// The last snapshot, so that a change to one knob can keep the others.
    last: Option<Snapshot>,
    /// What the machine can do, kept for the next time the panel is shown.
    caps: Capabilities,
    /// Anything the tray app wants to say, such as "the helper is not running".
    message: Option<String>,
    /// What is being changed at the moment, if anything.
    ///
    /// A platform profile takes several seconds to change, and the panel would
    /// otherwise sit there showing the old value with nothing to say for it.
    busy: Option<(String, Busy)>,
    /// What was changed, and the moment it stops being said.
    done: Option<(String, Instant)>,
    /// The choices the machine has not caught up with yet.
    pending: Pending,
    /// Where the jobs for the worker go.
    work: SyncSender<Work>,
}

impl Panel {
    /// Create the panel window and all of its controls.
    pub fn create(
        instance: windows::Win32::Foundation::HINSTANCE,
        owner: HWND,
        work: SyncSender<Work>,
    ) -> Result<Box<Panel>, String> {
        unsafe { register_class(instance)? };
        start_gdiplus();

        let panel = Box::new(Panel {
            hwnd: HWND(std::ptr::null_mut()),
            widgets: Vec::new(),
            notes: String::new(),
            fonts: Fonts {
                title: font(-20, 600),
                heading: font(-13, 600),
                body: font(-13, 400),
                value: font(-13, 600),
                small: font(-12, 400),
            },
            hover: None,
            pressed: None,
            focus: None,
            last: None,
            caps: Capabilities::default(),
            message: None,
            busy: None,
            done: None,
            pending: Pending::default(),
            work,
        });
        let raw = Box::into_raw(panel);
        PANEL.store(raw, Ordering::Release);

        let class = wide(CLASS_NAME);
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(class.as_ptr()),
                PCWSTR::from_raw(wide("Otter Power").as_ptr()),
                WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                WIDTH,
                HEIGHT,
                Some(owner),
                None,
                Some(instance),
                None,
            )
        };
        let hwnd = match hwnd {
            Ok(hwnd) => hwnd,
            Err(e) => return Err(format!("could not create the panel window: {e}")),
        };

        unsafe {
            (*raw).hwnd = hwnd;

            // The corners of the panel are rounded off, so that it looks like
            // part of the desktop rather than a rectangle stuck on it.
            let region = CreateRoundRectRgn(0, 0, WIDTH + 1, HEIGHT + 1, 14, 14);
            let _ = SetWindowRgn(hwnd, Some(region), true);
        }
        Ok(unsafe { Box::from_raw(raw) })
    }

    /// Show the panel with its top left corner at the given point.
    pub fn show_at(&mut self, x: i32, y: i32) {
        // The readings are put together when the panel is shown, rather than
        // every time the machine is read: a hidden panel has nothing to show.
        if let Some(snapshot) = self.last.clone() {
            let caps = self.caps.clone();
            let shown = self.shown(&snapshot);
            self.rebuild(&snapshot, &caps, &shown);
        }
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                WIDTH,
                HEIGHT,
                SET_WINDOW_POS_FLAGS(SWP_SHOWWINDOW.0),
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
        }
    }

    /// Hide the panel.
    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// True when the panel is on screen.
    pub fn is_visible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd).as_bool() }
    }

    /// Show what the snapshot says.
    pub fn update(&mut self, snapshot: &Snapshot, caps: &Capabilities) {
        self.caps = caps.clone();
        self.last = Some(snapshot.clone());

        // A hidden panel has nothing to show, so it is not rebuilt until it
        // is opened. That also keeps the readings from being drawn over and
        // over while nobody is looking at them.
        if !self.is_visible() {
            return;
        }

        self.repaint();
    }

    /// Draw the panel again with what is known now.
    ///
    /// This is used when something has changed that does not come with a new
    /// snapshot, such as a choice that has just been clicked.
    fn repaint(&mut self) {
        let Some(snapshot) = self.last.clone() else {
            return;
        };
        if !self.is_visible() {
            return;
        }
        let caps = self.caps.clone();
        self.notes = notes_text(&snapshot, &caps, self.message.as_deref());
        let shown = self.shown(&snapshot);
        self.rebuild(&snapshot, &caps, &shown);

        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Say that a change is on its way to the machine.
    ///
    /// The panel says nothing about it otherwise, and a change that takes
    /// several seconds looks like a change that did not happen.
    pub fn set_busy(&mut self, busy: Option<(String, Busy)>) {
        self.busy = busy;
    }

    /// Whether the panel is waiting for this kind of work.
    pub fn is_busy(&self, kind: Busy) -> bool {
        matches!(&self.busy, Some((_, busy)) if *busy == kind)
    }

    /// Say that a change has been made.
    ///
    /// It is said for a few seconds and then goes away, so that the panel
    /// does not keep talking about something that is long finished.
    pub fn set_done(&mut self, done: Option<String>) {
        self.done = done.map(|text| (text, Instant::now() + Duration::from_secs(6)));
    }

    /// What the line under the title says, if it is not the usual text.
    ///
    /// The second value is true while the change is still on its way.
    fn header_status(&self) -> Option<(&str, bool)> {
        if let Some((busy, _)) = &self.busy {
            return Some((busy.as_str(), true));
        }
        if let Some((done, until)) = &self.done {
            if Instant::now() < *until {
                return Some((done.as_str(), false));
            }
        }
        None
    }

    /// The choices as they are to be shown.
    ///
    /// The choices the user has made but the machine has not caught up with
    /// yet are taken first, so that a refresh that arrives with the old value
    /// does not undo the click.
    fn shown(&mut self, snapshot: &Snapshot) -> Shown {
        let limits = snapshot.limits.unwrap_or(PowerLimits::DEFAULT);

        let mut pending = self.pending;
        if pending.profile == snapshot.profile {
            pending.profile = None;
        }
        if pending.epp == snapshot.epp {
            pending.epp = None;
        }
        if pending.pl1 == Some(limits.pl1_watts) {
            pending.pl1 = None;
        }
        if pending.boost_mode == snapshot.boost_mode {
            pending.boost_mode = None;
        }
        let machine_burst = BurstChoice::from(limits);
        if pending.burst == Some(machine_burst) {
            pending.burst = None;
        }
        self.pending = pending;

        let burst = pending.burst.unwrap_or(machine_burst);
        let boost_mode = shown_boost_mode(burst, pending.boost_mode, snapshot.boost_mode);

        Shown {
            profile: pending.profile.or(snapshot.profile),
            epp: pending.epp.or(snapshot.epp),
            pl1: pending.pl1.unwrap_or(limits.pl1_watts),
            burst,
            boost_mode,
            panel_text: PanelText::load(),
        }
    }

    /// Work out everything that is to be drawn.
    fn rebuild(&mut self, snapshot: &Snapshot, caps: &Capabilities, shown: &Shown) {
        let mut widgets: Vec<Widget> = Vec::with_capacity(160);

        // The header.
        widgets.push(text(
            rect(MARGIN, 8, 520, 28),
            "Otter Power",
            Font::Title,
            COLOUR_TEXT,
            Align::Left,
        ));
        // The line under the title says what the applet covers, unless
        // something is being changed, in which case it says what is going on.
        let (subtitle, subtitle_colour) = match self.header_status() {
            Some((text, true)) => (text.to_string(), COLOUR_ACCENT),
            Some((text, false)) => (text.to_string(), COLOUR_TEXT_MID),
            None => (
                "Dell platform profile · CPU limits · energy preference · GPU".to_string(),
                COLOUR_TEXT_FAINT,
            ),
        };
        widgets.push(text(
            rect(MARGIN, 36, 860, 16),
            &subtitle,
            Font::Small,
            subtitle_colour,
            Align::Left,
        ));
        let profile = match shown.profile {
            Some(profile) => profile.label().to_string(),
            None => "unknown".to_string(),
        };
        let pill = rect(WIDTH - MARGIN - 168, 14, 168, 28);
        widgets.push(Widget {
            rect: pill,
            kind: WidgetKind::Panel {
                fill: COLOUR_ACCENT_FILL,
                edge: COLOUR_ACCENT,
            },
            choice: None,
        });
        widgets.push(text(
            inset(pill, 10, 0),
            &profile,
            Font::Heading,
            COLOUR_ACCENT,
            Align::Centre,
        ));

        // The readings.
        let cards: [(&str, &[&str]); 4] = [
            (
                "Power and load",
                &["Package power", "CPU max clock", "Throttle events"],
            ),
            ("Power source", &["Mains", "Input", "Battery", "Charge"]),
            ("GPU", &["Limit", "Temp", "Power", "Load", "VRAM"]),
            ("Sensors", &["CPU temp", "DIMM temp", "NVMe temp", "Fan speed"]),
        ];
        let values = reading_values(snapshot);
        let card_width = (WIDTH - 2 * MARGIN - 3 * READING_GAP) / 4;
        let mut index = 0;
        for (column, (heading, captions)) in cards.iter().enumerate() {
            let x = MARGIN + (column as i32) * (card_width + READING_GAP);
            widgets.push(Widget {
                rect: rect(x, READINGS_TOP, card_width, READING_CARD_HEIGHT),
                kind: WidgetKind::Panel {
                    fill: COLOUR_CARD,
                    edge: COLOUR_CARD_EDGE,
                },
                choice: None,
            });
            widgets.push(text(
                rect(x + 13, READINGS_TOP + 8, card_width - 26, 16),
                heading,
                Font::Heading,
                COLOUR_TEXT_MID,
                Align::Left,
            ));
            for (row, caption) in captions.iter().enumerate() {
                let y = READINGS_TOP + 34 + (row as i32) * 21;
                widgets.push(text(
                    rect(x + 13, y, 104, 18),
                    caption,
                    Font::Body,
                    COLOUR_TEXT_DIM,
                    Align::Left,
                ));
                let (value, severity) = values.get(index).cloned().unwrap_or_default();
                let colour = match severity {
                    Severity::Normal => COLOUR_TEXT,
                    Severity::Amber => COLOUR_AMBER,
                    Severity::Red => COLOUR_RED,
                };
                widgets.push(text(
                    rect(x + 117, y, card_width - 130, 18),
                    &value,
                    Font::Value,
                    colour,
                    Align::Right,
                ));
                index += 1;
            }
        }

        // The choices.
        let mut groups: Vec<Group> = Vec::new();

        if caps.platform_profile {
            groups.push(Group {
                title: "Platform profile",
                caption: None,
                items: Profile::ALL
                    .iter()
                    .enumerate()
                    .map(|(index, profile)| GroupItem {
                        text: profile.label().to_string(),
                        checked: shown.profile == Some(*profile),
                        choice: Choice::Profile(index),
                    })
                    .collect(),
            });
        }

        if caps.epp {
            groups.push(Group {
                title: "Energy preference",
                caption: None,
                items: Epp::ALL
                    .iter()
                    .enumerate()
                    .map(|(index, epp)| GroupItem {
                        text: epp.label().to_string(),
                        checked: shown.epp == Some(*epp),
                        choice: Choice::Epp(index),
                    })
                    .collect(),
            });
        }

        if caps.cpu_limits {
            groups.push(Group {
                title: "Sustained limit",
                caption: None,
                items: PowerLimits::PL1_CHOICES
                    .iter()
                    .enumerate()
                    .map(|(index, watts)| GroupItem {
                        text: format!("{watts} W"),
                        checked: shown.pl1 == *watts,
                        choice: Choice::Pl1(index),
                    })
                    .collect(),
            });
        }

        if caps.cpu_limits || caps.boost {
            groups.push(Group {
                title: "Burst window",
                caption: None,
                items: Self::burst_items(shown.burst, caps.cpu_limits),
            });
        }

        // The boost mode sits next to the burst window: one says whether the
        // processor may boost and for how long, the other says how eagerly it
        // does so.
        if caps.boost {
            groups.push(Group {
                title: "Boost mode",
                caption: shown.boost_mode.map(|mode| mode.full_name().to_string()),
                items: BoostMode::ON
                    .iter()
                    .enumerate()
                    .map(|(index, mode)| GroupItem {
                        text: mode.label().to_string(),
                        checked: shown.boost_mode == Some(*mode),
                        choice: Choice::BoostMode(index),
                    })
                    .collect(),
            });
        }

        groups.push(Group {
            title: "Panel text",
            caption: None,
            items: [
                ("Off", PanelText::Off),
                ("CPU temp", PanelText::CpuTemp),
                ("Package power", PanelText::PackagePower),
                ("Both", PanelText::Both),
            ]
            .iter()
            .enumerate()
            .map(|(index, (label, mode))| GroupItem {
                text: (*label).to_string(),
                checked: shown.panel_text == *mode,
                choice: Choice::PanelText(index),
            })
            .collect(),
        });

        for (number, group) in groups.iter().enumerate() {
            let column = (number % 3) as i32;
            let row = (number / 3) as i32;
            let x = MARGIN + column * (CONTROL_CARD_WIDTH + CONTROL_CARD_GAP);
            let y = CONTROLS_TOP + row * (CONTROL_CARD_HEIGHT + CONTROL_ROW_GAP);
            widgets.push(Widget {
                rect: rect(x, y, CONTROL_CARD_WIDTH, CONTROL_CARD_HEIGHT),
                kind: WidgetKind::Panel {
                    fill: COLOUR_CARD,
                    edge: COLOUR_CARD_EDGE,
                },
                choice: None,
            });
            widgets.push(text(
                rect(x + 12, y + 7, CONTROL_CARD_WIDTH - 24, 16),
                group.title,
                Font::Heading,
                COLOUR_TEXT_MID,
                Align::Left,
            ));
            if let Some(caption) = &group.caption {
                widgets.push(text(
                    rect(x + 12, y + 7, CONTROL_CARD_WIDTH - 24, 16),
                    caption,
                    Font::Small,
                    COLOUR_TEXT_DIM,
                    Align::Right,
                ));
            }

            let inner = CONTROL_CARD_WIDTH - 24;
            let left = x + 12;
            let right = left + inner;
            // The chips are only as wide as their labels, and they are laid
            // out in as many rows as they need. A panel that is driven by a
            // mouse does not need the room a finger would.
            let dc = unsafe { GetDC(Some(self.hwnd)) };
            let mut cursor_x = left;
            let mut cursor_y = y + 30;
            for item in group.items.iter() {
                let width = chip_width(dc, &item.text, self.fonts.body);
                if cursor_x + width > right && cursor_x > left {
                    cursor_x = left;
                    cursor_y += CHIP_HEIGHT + CHIP_GAP;
                }
                widgets.push(Widget {
                    rect: rect(cursor_x, cursor_y, width, CHIP_HEIGHT),
                    kind: WidgetKind::Chip {
                        text: item.text.clone(),
                        checked: item.checked,
                    },
                    choice: Some(item.choice),
                });
                cursor_x += width + CHIP_GAP;
            }
            if !dc.0.is_null() {
                unsafe {
                    let _ = ReleaseDC(Some(self.hwnd), dc);
                }
            }
        }

        // The notes and the buttons.
        widgets.push(Widget {
            rect: rect(MARGIN, NOTES_TOP, 760, NOTES_HEIGHT),
            kind: WidgetKind::Panel {
                fill: COLOUR_CARD,
                edge: COLOUR_CARD_EDGE,
            },
            choice: None,
        });
        let reapply = rect(WIDTH - MARGIN - 110, NOTES_TOP + 15, 110, 32);
        let refresh = rect(reapply.left - 8 - 90, NOTES_TOP + 15, 90, 32);
        widgets.push(Widget {
            rect: refresh,
            kind: WidgetKind::Button {
                text: "Refresh".to_string(),
                primary: false,
            },
            choice: Some(Choice::Refresh),
        });
        widgets.push(Widget {
            rect: reapply,
            kind: WidgetKind::Button {
                text: "Re-apply".to_string(),
                primary: true,
            },
            choice: Some(Choice::Reapply),
        });

        self.widgets = widgets;
    }

    /// The chips of the burst group.
    ///
    /// The first one is "no burst": the processor's boost is switched off, so
    /// the sustained limit is the only limit there is. The rest are the
    /// windows the burst may last for. The windows are only offered when
    /// there is a backend that can set them.
    fn burst_items(burst: BurstChoice, windows: bool) -> Vec<GroupItem> {
        let mut items = vec![GroupItem {
            text: "No burst".to_string(),
            checked: burst == BurstChoice::Off,
            choice: Choice::Burst(0),
        }];
        if windows {
            for (index, seconds) in PowerLimits::WINDOW_CHOICES.iter().enumerate() {
                items.push(GroupItem {
                    text: format!("{seconds} s"),
                    checked: burst == BurstChoice::Window(*seconds),
                    choice: Choice::Burst(index + 1),
                });
            }
        }
        items
    }

    /// Handle a click on one of the choices.
    ///
    /// The change itself is done by the worker, which talks to the helper
    /// service. The click only records the choice and asks for the work, so
    /// that the window never stops answering the mouse.
    fn on_choice(&mut self, choice: Choice) {
        match choice {
            Choice::Refresh => {
                self.busy = Some(("reading the machine…".to_string(), Busy::Reading));
                // The panel is showing the GPU, and the user has asked for the
                // readings, so the card is woken up for them.
                self.request(Work::Refresh {
                    gpu: true,
                    force: true,
                });
            }
            Choice::Reapply => {
                self.busy = Some(("re-applying the saved settings…".to_string(), Busy::Writing));
                self.request(Work::Reapply);
            }
            Choice::Profile(index) => {
                let profile = Profile::ALL[index];
                self.pending.profile = Some(profile);
                self.busy = Some((
                    format!("setting the platform profile to {}…", profile.label()),
                    Busy::Writing,
                ));
                self.request(Work::SetProfile(profile));
            }
            Choice::Epp(index) => {
                let epp = Epp::ALL[index];
                self.pending.epp = Some(epp);
                self.busy = Some((
                    format!("setting the energy preference to {}…", epp.label()),
                    Busy::Writing,
                ));
                self.request(Work::SetEpp(epp));
            }
            Choice::Pl1(index) => {
                let watts = PowerLimits::PL1_CHOICES[index];
                let mut limits = self.current_limits();
                limits.pl1_watts = watts;
                self.pending.pl1 = Some(watts);
                self.busy = Some((
                    format!("setting the sustained limit to {watts} W…"),
                    Busy::Writing,
                ));
                self.request(Work::SetLimits(limits));
            }
            Choice::Burst(index) => {
                let burst = if index == 0 {
                    BurstChoice::Off
                } else {
                    BurstChoice::Window(PowerLimits::WINDOW_CHOICES[index - 1])
                };
                let mut limits = self.current_limits();
                match burst {
                    // The boost is switched off, so there is no window for the
                    // burst any more. The window that is on the machine stays
                    // as it is: it is what the boost goes back to.
                    BurstChoice::Off => {
                        limits.burst = false;
                        // The boost is off, so no mode is in use.
                        self.pending.boost_mode = None;
                    }
                    BurstChoice::Window(seconds) => {
                        limits.window_s = seconds;
                        limits.burst = true;
                    }
                }
                self.pending.burst = Some(burst);
                self.busy = Some((
                    match burst {
                        BurstChoice::Off => "switching the boost off…".to_string(),
                        BurstChoice::Window(seconds) => {
                            format!("setting the burst window to {seconds} s…")
                        }
                    },
                    Busy::Writing,
                ));
                self.request(Work::SetLimits(limits));
            }
            Choice::BoostMode(index) => {
                let mode = BoostMode::ON[index];
                self.pending.boost_mode = Some(mode);
                // Every mode leaves the boost on, so the burst is no longer
                // off: the window it had is the one it goes back to.
                let window = self.current_limits().window_s;
                self.pending.burst = Some(BurstChoice::Window(window));
                self.busy = Some((
                    format!("setting the boost mode to {}…", mode.full_name()),
                    Busy::Writing,
                ));
                self.request(Work::SetBoostMode(mode));
            }
            Choice::PanelText(index) => {
                let modes = [
                    PanelText::Off,
                    PanelText::CpuTemp,
                    PanelText::PackagePower,
                    PanelText::Both,
                ];
                // The choice belongs to the person at the keyboard, so it is
                // saved here rather than in the machine-wide settings. The
                // helper service has nothing to do with it.
                let _ = modes[index].save();
            }
        }

        // Draw the choice that was clicked straight away, so that the panel
        // says the change is on its way rather than sitting on the old value.
        self.repaint();
    }

    /// The limits as the machine and the choices made so far together have
    /// them.
    ///
    /// The choices the user has made are taken first, so that a second click
    /// before the machine has caught up with the first one does not undo it.
    fn current_limits(&self) -> PowerLimits {
        let machine = self
            .last
            .as_ref()
            .and_then(|snapshot| snapshot.limits)
            .unwrap_or(PowerLimits::DEFAULT);
        let burst = self.pending.burst.unwrap_or(BurstChoice::from(machine));
        let window_s = match burst {
            BurstChoice::Off => machine.window_s,
            BurstChoice::Window(seconds) => seconds,
        };
        PowerLimits {
            pl1_watts: self.pending.pl1.unwrap_or(machine.pl1_watts),
            window_s,
            burst: matches!(burst, BurstChoice::Window(_)),
        }
    }

    /// Hand a job to the worker.
    fn request(&mut self, job: Work) {
        if self.work.try_send(job).is_err() {
            self.message = Some("the applet is busy; try again in a moment".to_string());
        }
    }

    /// Remember the snapshot.
    pub fn set_snapshot(&mut self, snapshot: Snapshot) {
        self.last = Some(snapshot);
    }

    /// Say something extra, such as "the change did not work".
    pub fn set_message(&mut self, message: Option<String>) {
        self.message = message;
    }

    /// Take back a choice that the machine refused.
    ///
    /// The panel shows a choice until the machine agrees with it, so a change
    /// that was refused has to be forgotten; otherwise the panel would keep
    /// showing something the machine is not doing.
    pub fn forget(&mut self, failed: Failed) {
        match failed {
            Failed::Profile => self.pending.profile = None,
            Failed::Epp => self.pending.epp = None,
            Failed::Limits => {
                self.pending.pl1 = None;
                self.pending.burst = None;
            }
            Failed::BoostMode => {
                // Choosing a mode also switches the burst on, so both of the
                // choices have to be taken back together.
                self.pending.boost_mode = None;
                self.pending.burst = None;
            }
        }
    }

    /// The choice under the given point, if there is one.
    fn choice_at(&self, x: i32, y: i32) -> Option<Choice> {
        // The last widget with a choice under the point is the one on top.
        self.widgets
            .iter()
            .rev()
            .find(|widget| {
                widget.choice.is_some()
                    && widget.rect.left <= x
                    && x < widget.rect.right
                    && widget.rect.top <= y
                    && y < widget.rect.bottom
            })
            .and_then(|widget| widget.choice)
    }

    /// The box a choice is drawn in.
    fn rect_of(&self, choice: Choice) -> Option<RECT> {
        self.widgets
            .iter()
            .find(|widget| widget.choice == Some(choice))
            .map(|widget| widget.rect)
    }

    /// Paint one choice again.
    ///
    /// Only the box that changed is painted, rather than the whole panel:
    /// moving the mouse over the choices would otherwise have the whole
    /// panel repainted under the pointer, several times a second.
    fn repaint_choice(&self, hwnd: HWND, choice: Choice) {
        if let Some(rect) = self.rect_of(choice) {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), Some(&rect), false);
            }
        }
    }

    /// Move the keyboard on to the next choice.
    fn move_focus(&mut self, forward: bool) {
        let choices: Vec<Choice> = self
            .widgets
            .iter()
            .filter_map(|widget| widget.choice)
            .collect();
        if choices.is_empty() {
            return;
        }
        let position = self
            .focus
            .and_then(|focus| choices.iter().position(|choice| *choice == focus));
        let next = match position {
            Some(position) if forward => (position + 1) % choices.len(),
            Some(position) => (position + choices.len() - 1) % choices.len(),
            None if forward => 0,
            None => choices.len() - 1,
        };
        let previous = self.focus;
        self.focus = Some(choices[next]);
        // The ring moves from one box to another, so only those two are
        // painted again.
        if let Some(previous) = previous {
            self.repaint_choice(self.hwnd, previous);
        }
        self.repaint_choice(self.hwnd, choices[next]);
    }
}

impl BurstChoice {
    /// The burst as the limits carry it.
    fn from(limits: PowerLimits) -> BurstChoice {
        if limits.burst {
            BurstChoice::Window(limits.window_s)
        } else {
            BurstChoice::Off
        }
    }
}

/// The boost mode to show.
///
/// With the boost switched off there is no mode in use, whatever the machine
/// still says: it is about to say the same thing. With it on, the mode the
/// user has just chosen is shown first, so that the panel says the change is
/// on its way rather than sitting on the old value.
fn shown_boost_mode(
    burst: BurstChoice,
    pending: Option<BoostMode>,
    machine: Option<BoostMode>,
) -> Option<BoostMode> {
    match burst {
        BurstChoice::Off => Some(BoostMode::Disabled),
        BurstChoice::Window(_) => pending.or(machine),
    }
}

/// The readings, in the order the cards show them.
fn reading_values(snapshot: &Snapshot) -> Vec<(String, Severity)> {
    let limits = TemperatureLimits::default();
    let mut out: Vec<(String, Severity)> = Vec::with_capacity(16);

    // Power and load.
    out.push((
        match snapshot.package_watts {
            Some(value) => format!("{value:.1} W"),
            None => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    out.push((
        match snapshot.max_clock_mhz {
            Some(mhz) => format!("{mhz} MHz"),
            None => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    out.push((
        match snapshot.throttle_events {
            Some(count) => count.to_string(),
            None => "n/a".to_string(),
        },
        Severity::Normal,
    ));

    // Power source.
    let mains = if snapshot.power.on_mains {
        match snapshot.power.adapter_watts {
            Some(watts) => format!("OK · {watts} W"),
            None => "OK".to_string(),
        }
    } else if snapshot.power.inputs.is_empty() {
        "On battery".to_string()
    } else {
        "Not connected".to_string()
    };
    out.push((mains, Severity::Normal));
    out.push((
        if snapshot.power.inputs.is_empty() {
            "none".to_string()
        } else {
            snapshot.power.inputs.join("  |  ")
        },
        Severity::Normal,
    ));
    out.push((
        match (
            snapshot.power.battery_status.as_deref(),
            snapshot.power.battery_w,
        ) {
            (Some("Discharging"), Some(watts)) => format!("↓ {watts:.1} W out"),
            (Some("Charging"), Some(watts)) => format!("↑ {watts:.1} W in"),
            (Some("AC"), _) => "Idle (on mains)".to_string(),
            (Some(status), None) => status.to_string(),
            (Some(status), Some(_)) => format!("idle ({})", status.to_lowercase()),
            _ => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    out.push((
        match snapshot.power.charge_pct {
            Some(pct) => format!("{pct} %"),
            None => "n/a".to_string(),
        },
        Severity::Normal,
    ));

    // GPU.
    out.push((
        match (
            snapshot.gpu.power_limit_w,
            snapshot.gpu.power_limit_max_w,
        ) {
            (Some(limit), Some(max)) => format!("{limit} / {max} W"),
            (Some(limit), None) => format!("{limit} W"),
            (None, _) if snapshot.gpu.asleep => "asleep".to_string(),
            (None, _) => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    let gpu_temp = snapshot.gpu.temp_c;
    out.push((
        match gpu_temp {
            Some(value) => format!("{value:.0} °C"),
            None if snapshot.gpu.asleep => "asleep".to_string(),
            None => "n/a".to_string(),
        },
        level_of(gpu_temp, limits.gpu_amber, limits.gpu_red),
    ));
    out.push((
        match (snapshot.gpu.power_w, snapshot.gpu.power_limit_w) {
            (Some(draw), Some(limit)) => format!("{draw:.0} / {limit} W"),
            (Some(draw), None) => format!("{draw:.0} W"),
            (None, _) if snapshot.gpu.asleep => "asleep".to_string(),
            (None, _) => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    out.push((
        match snapshot.gpu.util_pct {
            Some(value) => format!("{value:.0} %"),
            None if snapshot.gpu.asleep => "asleep".to_string(),
            None => "n/a".to_string(),
        },
        Severity::Normal,
    ));
    out.push((
        match (snapshot.gpu.vram_used_mib, snapshot.gpu.vram_total_mib) {
            (Some(used), Some(total)) => format!("{used} / {total} MiB"),
            _ if snapshot.gpu.asleep => "asleep".to_string(),
            _ => "n/a".to_string(),
        },
        Severity::Normal,
    ));

    // Sensors.
    out.push((
        match snapshot.temps.cpu {
            Some(value) => format!("{value:.0} °C"),
            None => "n/a".to_string(),
        },
        level_of(snapshot.temps.cpu, limits.cpu_amber, limits.cpu_red),
    ));
    out.push((
        match snapshot.temps.dimm {
            Some(value) => format!("{value:.0} °C"),
            None => "n/a".to_string(),
        },
        level_of(snapshot.temps.dimm, limits.dimm_amber, limits.dimm_red),
    ));
    out.push((
        match snapshot.temps.nvme {
            Some(value) => format!("{value:.0} °C"),
            None => "n/a".to_string(),
        },
        level_of(snapshot.temps.nvme, limits.nvme_amber, limits.nvme_red),
    ));
    out.push((
        if snapshot.fan_rpm.is_empty() {
            "n/a".to_string()
        } else {
            snapshot
                .fan_rpm
                .iter()
                .enumerate()
                .map(|(index, rpm)| format!("F{}: {rpm} RPM", index + 1))
                .collect::<Vec<_>>()
                .join("  ")
        },
        Severity::Normal,
    ));

    out
}

/// How serious a temperature is.
fn level_of(value: Option<f32>, amber: f32, red: f32) -> Severity {
    match value {
        None => Severity::Normal,
        Some(value) if value >= red => Severity::Red,
        Some(value) if value >= amber => Severity::Amber,
        Some(_) => Severity::Normal,
    }
}

/// A piece of text.
fn text(rect: RECT, text: &str, font: Font, colour: u32, align: Align) -> Widget {
    Widget {
        rect,
        kind: WidgetKind::Text {
            text: text.to_string(),
            font,
            colour,
            align,
        },
        choice: None,
    }
}

/// A rectangle, built from its top left corner and its size.
fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// A rectangle with some of it taken off.
fn inset(rect: RECT, horizontal: i32, vertical: i32) -> RECT {
    RECT {
        left: rect.left + horizontal,
        top: rect.top + vertical,
        right: rect.right - horizontal,
        bottom: rect.bottom - vertical,
    }
}

/// A colour as Windows wants it.
fn colorref(colour: u32) -> COLORREF {
    let red = colour & 0xFF;
    let green = (colour >> 8) & 0xFF;
    let blue = (colour >> 16) & 0xFF;
    COLORREF(red | (green << 8) | (blue << 16))
}

/// A colour as GDI+ wants it.
fn argb(colour: u32) -> u32 {
    0xFF00_0000 | colour
}

/// A font.
fn font(height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_DONTCARE.0 as u32,
            PCWSTR::from_raw(wide("Segoe UI").as_ptr()),
        )
    }
}

/// Start GDI+, which is what draws the rounded corners.
fn start_gdiplus() {
    if !GDI_TOKEN.load(Ordering::Acquire).is_null() {
        return;
    }
    let input = GdiplusStartupInput {
        GdiplusVersion: 1,
        DebugEventCallback: 0,
        SuppressBackgroundThread: windows::Win32::Foundation::FALSE,
        SuppressExternalCodecs: windows::Win32::Foundation::FALSE,
    };
    let mut token: usize = 0;
    unsafe {
        if !gdi_ok(GdiplusStartup(&mut token, &input, std::ptr::null_mut())) {
            return;
        }
    }
    let slot = Box::into_raw(Box::new(token));
    GDI_TOKEN.store(slot, Ordering::Release);
}

/// Whether a GDI+ call went well.
///
/// GDI+ answers with its own status code rather than an HRESULT: zero means
/// that it worked.
fn gdi_ok(status: Status) -> bool {
    status.0 == 0
}

/// The panel's window procedure.
pub unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let panel = PANEL.load(Ordering::Acquire);
    match msg {
        WM_PAINT => {
            if !panel.is_null() {
                paint(hwnd, &*panel);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !panel.is_null() {
                let (x, y) = point(lparam);
                let choice = (*panel).choice_at(x, y);
                if choice != (*panel).hover {
                    // Only the two boxes that changed are painted again.
                    if let Some(previous) = (*panel).hover {
                        (*panel).repaint_choice(hwnd, previous);
                    }
                    (*panel).hover = choice;
                    if let Some(choice) = choice {
                        (*panel).repaint_choice(hwnd, choice);
                    }
                }
                set_cursor(choice.is_some());
                // The panel is told when the mouse leaves it, so that the
                // highlight can be taken away.
                track_leave(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if !panel.is_null() {
                if let Some(previous) = (*panel).hover.take() {
                    (*panel).repaint_choice(hwnd, previous);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !panel.is_null() {
                let (x, y) = point(lparam);
                let choice = (*panel).choice_at(x, y);
                let old_focus = (*panel).focus;
                (*panel).pressed = choice;
                if choice.is_some() {
                    (*panel).focus = choice;
                    let _ = SetCapture(hwnd);
                }
                // The box under the mouse and the one that had the focus are
                // the only ones that look different now.
                if let Some(old_focus) = old_focus {
                    (*panel).repaint_choice(hwnd, old_focus);
                }
                if let Some(choice) = choice {
                    (*panel).repaint_choice(hwnd, choice);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !panel.is_null() {
                let (x, y) = point(lparam);
                let choice = (*panel).choice_at(x, y);
                let pressed = (*panel).pressed.take();
                let _ = ReleaseCapture();
                if pressed.is_some() && pressed == choice {
                    if let Some(choice) = choice {
                        (*panel).on_choice(choice);
                    }
                }
                if let Some(pressed) = pressed {
                    (*panel).repaint_choice(hwnd, pressed);
                }
                if let Some(choice) = choice {
                    (*panel).repaint_choice(hwnd, choice);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if !panel.is_null() {
                // The keys are compared rather than matched: the virtual key
                // codes are constants of a type that cannot be used in a
                // pattern.
                let key = wparam.0 as u16;
                if key == VK_TAB.0 || key == VK_DOWN.0 || key == VK_RIGHT.0 {
                    (*panel).move_focus(true);
                    return LRESULT(0);
                }
                if key == VK_UP.0 || key == VK_LEFT.0 {
                    (*panel).move_focus(false);
                    return LRESULT(0);
                }
                if key == VK_SPACE.0 || key == VK_RETURN.0 {
                    if let Some(choice) = (*panel).focus {
                        (*panel).on_choice(choice);
                        return LRESULT(0);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            // Clicking away closes the panel, the way a popup should.
            if (wparam.0 & 0xFFFF) == windows::Win32::UI::WindowsAndMessaging::WA_INACTIVE as usize
            {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The point of a mouse message, in the panel's own coordinates.
fn point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

/// Show the hand when the mouse is over something that can be clicked.
unsafe fn set_cursor(over: bool) {
    let cursor = if over {
        LoadCursorW(None, IDC_HAND)
    } else {
        LoadCursorW(None, IDC_ARROW)
    };
    if let Ok(cursor) = cursor {
        let _ = SetCursor(Some(cursor));
    }
}

/// Ask to be told when the mouse leaves the panel.
unsafe fn track_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = TrackMouseEvent(&mut track);
}

/// Paint the panel.
///
/// The whole panel is drawn into a bitmap first and then put on the screen in
/// one piece. Painting straight onto the window would show the bare background
/// for a moment before the cards and the text arrive, and since the readings
/// are refreshed every second or so, that reads as a flicker.
unsafe fn paint(hwnd: HWND, panel: &Panel) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let width = client.right - client.left;
    let height = client.bottom - client.top;

    let memory = CreateCompatibleDC(Some(dc));
    let bitmap = CreateCompatibleBitmap(dc, width, height);
    if memory.0.is_null() || bitmap.0.is_null() {
        // No bitmap: fall back to painting straight onto the window.
        if !bitmap.0.is_null() {
            let _ = DeleteObject(bitmap.into());
        }
        if !memory.0.is_null() {
            let _ = DeleteDC(memory);
        }
        draw_panel(dc, &client, panel);
        let _ = EndPaint(hwnd, &ps);
        return;
    }
    let previous = SelectObject(memory, bitmap.into());

    draw_panel(memory, &client, panel);

    let _ = BitBlt(dc, 0, 0, width, height, Some(memory), 0, 0, SRCCOPY);

    let _ = SelectObject(memory, previous);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(memory);
    let _ = EndPaint(hwnd, &ps);
}

/// Draw the whole panel onto the given device context.
unsafe fn draw_panel(dc: HDC, client: &RECT, panel: &Panel) {
    let brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(colorref(COLOUR_WINDOW));
    let _ = FillRect(dc, client, brush);
    let _ = DeleteObject(brush.into());

    // The shapes.
    let mut graphics: *mut GpGraphics = std::ptr::null_mut();
    if gdi_ok(GdipCreateFromHDC(dc, &mut graphics)) {
        let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        for widget in &panel.widgets {
            match &widget.kind {
                WidgetKind::Panel { fill, edge } => {
                    rounded_rect(graphics, widget.rect, CARD_RADIUS, *fill, *edge);
                }
                WidgetKind::Chip { checked, .. } => {
                    let over = panel.hover == widget.choice;
                    let down = panel.pressed == widget.choice;
                    let (fill, edge) = chip_colours(*checked, over, down);
                    rounded_rect(graphics, widget.rect, CHIP_RADIUS, fill, edge);
                    let centre_x = (widget.rect.left + 12) as f32;
                    let centre_y = (widget.rect.top + widget.rect.bottom) as f32 / 2.0;
                    let colour = if *checked { COLOUR_ACCENT } else { COLOUR_MARK };
                    radio_mark(graphics, centre_x, centre_y, 5.0, *checked, colour);
                }
                WidgetKind::Button { primary, .. } => {
                    let over = panel.hover == widget.choice;
                    let down = panel.pressed == widget.choice;
                    let (fill, edge) = button_colours(*primary, over, down);
                    rounded_rect(graphics, widget.rect, 6, fill, edge);
                }
                WidgetKind::Text { .. } => {}
            }
        }
        // The focus ring.
        if let Some(focus) = panel.focus {
            if let Some(widget) = panel
                .widgets
                .iter()
                .find(|widget| widget.choice == Some(focus))
            {
                let ring = RECT {
                    left: widget.rect.left - 2,
                    top: widget.rect.top - 2,
                    right: widget.rect.right + 2,
                    bottom: widget.rect.bottom + 2,
                };
                outline(graphics, ring, 13, COLOUR_ACCENT);
            }
        }
        let _ = GdipDeleteGraphics(graphics);
    }

    // The text.
    for widget in &panel.widgets {
        if let WidgetKind::Text {
            text,
            font,
            colour,
            align,
        } = &widget.kind
        {
            draw_text(dc, widget.rect, text, *font, *colour, *align, &panel.fonts);
        }
        if let WidgetKind::Chip { text, .. } = &widget.kind {
            draw_text(
                dc,
                chip_text_rect(widget.rect),
                text,
                Font::Body,
                COLOUR_TEXT,
                Align::Left,
                &panel.fonts,
            );
        }
        if let WidgetKind::Button { text, .. } = &widget.kind {
            draw_text(
                dc,
                widget.rect,
                text,
                Font::Heading,
                COLOUR_TEXT,
                Align::Centre,
                &panel.fonts,
            );
        }
    }

    // The notes, along the bottom of the panel.
    draw_notes(
        dc,
        rect(MARGIN + 12, NOTES_TOP + 6, 736, NOTES_HEIGHT - 12),
        &panel.notes,
        &panel.fonts,
    );

    let _ = SetBkMode(dc, TRANSPARENT);
}

/// The box the text of a chip goes in.
///
/// The radio mark takes the left of the chip and a little room is kept on
/// the right, so that the label does not touch the edge.
fn chip_text_rect(rect: RECT) -> RECT {
    RECT {
        left: rect.left + CHIP_MARK,
        top: rect.top,
        right: rect.right - CHIP_RIGHT,
        bottom: rect.bottom,
    }
}

/// How wide a chip has to be for its label.
fn chip_width(dc: HDC, text: &str, font: HFONT) -> i32 {
    let buffer: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    if !buffer.is_empty() {
        let old = unsafe { SelectObject(dc, font.into()) };
        unsafe {
            let _ = GetTextExtentPoint32W(dc, &buffer, &mut size);
        }
        let _ = unsafe { SelectObject(dc, old) };
    }
    size.cx + CHIP_MARK + CHIP_RIGHT
}

/// Draw the notes in the card at the bottom of the panel.
///
/// The notes are one per line. As many as fit are drawn; when there are
/// more, the last one that fits ends in an ellipsis.
unsafe fn draw_notes(dc: HDC, area: RECT, notes: &str, fonts: &Fonts) {
    let line_height = 16;
    let lines: Vec<&str> = notes.split("\r\n").collect();
    let room = ((area.bottom - area.top) / line_height).max(1) as usize;
    for (index, line) in lines.iter().enumerate().take(room) {
        let last = index + 1 == room && lines.len() > room;
        let text = if last {
            format!("{line} ...")
        } else {
            (*line).to_string()
        };
        draw_text(
            dc,
            rect(area.left, area.top + index as i32 * line_height, area.right - area.left, line_height),
            &text,
            Font::Small,
            COLOUR_TEXT_DIM,
            Align::Left,
            fonts,
        );
    }
}

/// The colours of a chip.
fn chip_colours(checked: bool, over: bool, down: bool) -> (u32, u32) {
    if checked {
        let fill = if down {
            COLOUR_ACCENT_FILL_HOVER
        } else if over {
            COLOUR_ACCENT_FILL_HOVER
        } else {
            COLOUR_ACCENT_FILL
        };
        (fill, COLOUR_ACCENT)
    } else {
        let fill = if down {
            COLOUR_CHIP
        } else if over {
            COLOUR_CHIP_HOVER
        } else {
            COLOUR_CHIP
        };
        let edge = if over {
            COLOUR_CHIP_EDGE_HOVER
        } else {
            COLOUR_CHIP_EDGE
        };
        (fill, edge)
    }
}

/// The colours of a button.
fn button_colours(primary: bool, over: bool, down: bool) -> (u32, u32) {
    if primary {
        let fill = if down || over {
            COLOUR_PRIMARY_HOVER
        } else {
            COLOUR_PRIMARY
        };
        (fill, COLOUR_PRIMARY_HOVER)
    } else {
        let fill = if down {
            COLOUR_SECONDARY
        } else if over {
            COLOUR_SECONDARY_HOVER
        } else {
            COLOUR_SECONDARY
        };
        (fill, COLOUR_CHIP_EDGE)
    }
}

/// Draw a rounded rectangle.
unsafe fn rounded_rect(
    graphics: *mut GpGraphics,
    rect: RECT,
    radius: i32,
    fill: u32,
    edge: u32,
) {
    let x = rect.left as f32;
    let y = rect.top as f32;
    let width = (rect.right - rect.left) as f32;
    let height = (rect.bottom - rect.top) as f32;
    let diameter = (radius * 2) as f32;

    let mut path: *mut GpPath = std::ptr::null_mut();
    if !gdi_ok(GdipCreatePath(FillModeAlternate, &mut path)) {
        return;
    }
    let _ = GdipAddPathArc(path, x, y, diameter, diameter, 180.0, 90.0);
    let _ = GdipAddPathArc(
        path,
        x + width - diameter,
        y,
        diameter,
        diameter,
        270.0,
        90.0,
    );
    let _ = GdipAddPathArc(
        path,
        x + width - diameter,
        y + height - diameter,
        diameter,
        diameter,
        0.0,
        90.0,
    );
    let _ = GdipAddPathArc(
        path,
        x,
        y + height - diameter,
        diameter,
        diameter,
        90.0,
        90.0,
    );
    let _ = GdipClosePathFigures(path);

    let mut brush: *mut GpSolidFill = std::ptr::null_mut();
    if gdi_ok(GdipCreateSolidFill(argb(fill), &mut brush)) {
        let _ = GdipFillPath(graphics, brush.cast(), path);
        let _ = GdipDeleteBrush(brush.cast());
    }
    if edge != 0 {
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if gdi_ok(GdipCreatePen1(argb(edge), 1.0, UnitPixel, &mut pen)) {
            let _ = GdipDrawPath(graphics, pen, path);
            let _ = GdipDeletePen(pen);
        }
    }
    let _ = GdipDeletePath(path);
}

/// Draw a rounded rectangle with nothing inside it.
unsafe fn outline(graphics: *mut GpGraphics, rect: RECT, radius: i32, colour: u32) {
    let x = rect.left as f32;
    let y = rect.top as f32;
    let width = (rect.right - rect.left) as f32;
    let height = (rect.bottom - rect.top) as f32;
    let diameter = (radius * 2) as f32;

    let mut path: *mut GpPath = std::ptr::null_mut();
    if !gdi_ok(GdipCreatePath(FillModeAlternate, &mut path)) {
        return;
    }
    let _ = GdipAddPathArc(path, x, y, diameter, diameter, 180.0, 90.0);
    let _ = GdipAddPathArc(
        path,
        x + width - diameter,
        y,
        diameter,
        diameter,
        270.0,
        90.0,
    );
    let _ = GdipAddPathArc(
        path,
        x + width - diameter,
        y + height - diameter,
        diameter,
        diameter,
        0.0,
        90.0,
    );
    let _ = GdipAddPathArc(
        path,
        x,
        y + height - diameter,
        diameter,
        diameter,
        90.0,
        90.0,
    );
    let _ = GdipClosePathFigures(path);

    let mut pen: *mut GpPen = std::ptr::null_mut();
    if gdi_ok(GdipCreatePen1(argb(colour), 1.0, UnitPixel, &mut pen)) {
        let _ = GdipDrawPath(graphics, pen, path);
        let _ = GdipDeletePen(pen);
    }
    let _ = GdipDeletePath(path);
}

/// Draw the mark of a radio chip.
unsafe fn radio_mark(
    graphics: *mut GpGraphics,
    centre_x: f32,
    centre_y: f32,
    radius: f32,
    checked: bool,
    colour: u32,
) {
    if checked {
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if gdi_ok(GdipCreateSolidFill(argb(colour), &mut brush)) {
            let _ = GdipFillEllipse(
                graphics,
                brush.cast(),
                centre_x - radius,
                centre_y - radius,
                radius * 2.0,
                radius * 2.0,
            );
            let _ = GdipDeleteBrush(brush.cast());
        }
    } else {
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if gdi_ok(GdipCreatePen1(argb(colour), 1.2, UnitPixel, &mut pen)) {
            let _ = GdipDrawEllipse(
                graphics,
                pen,
                centre_x - radius,
                centre_y - radius,
                radius * 2.0,
                radius * 2.0,
            );
            let _ = GdipDeletePen(pen);
        }
    }
}

/// Draw a piece of text.
unsafe fn draw_text(
    dc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    text: &str,
    font: Font,
    colour: u32,
    align: Align,
    fonts: &Fonts,
) {
    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    if buffer.is_empty() {
        return;
    }
    let mut area = rect;
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, colorref(colour));
    let old = SelectObject(dc, fonts.get(font).into());
    let format: DRAW_TEXT_FORMAT = match align {
        Align::Left => DT_LEFT,
        Align::Right => DT_RIGHT,
        Align::Centre => DT_CENTER,
    };
    let _ = DrawTextW(
        dc,
        &mut buffer,
        &mut area,
        format | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    let _ = SelectObject(dc, old);
}

/// Register the panel's window class.
unsafe fn register_class(instance: windows::Win32::Foundation::HINSTANCE) -> Result<(), String> {
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
        lpfnWndProc: Some(panel_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: windows::Win32::UI::WindowsAndMessaging::HICON(std::ptr::null_mut()),
        hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, IDC_ARROW)
            .unwrap_or(windows::Win32::UI::WindowsAndMessaging::HCURSOR(
                std::ptr::null_mut(),
            )),
        hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR::from_raw(wide(CLASS_NAME).as_ptr()),
        hIconSm: windows::Win32::UI::WindowsAndMessaging::HICON(std::ptr::null_mut()),
    };
    if RegisterClassExW(&class) == 0 {
        return Err("could not register the panel window class".to_string());
    }
    Ok(())
}

/// The notes shown at the bottom of the panel.
fn notes_text(snapshot: &Snapshot, caps: &Capabilities, extra: Option<&str>) -> String {
    let mut notes: Vec<String> = snapshot.notes.clone();
    notes.extend(caps.notes.iter().cloned());
    if let Some(extra) = extra {
        notes.insert(0, extra.to_string());
    }
    if notes.is_empty() {
        "Everything is available.".to_string()
    } else {
        // One note per line, so that the box can be scrolled when there are
        // several of them.
        notes.join("\r\n")
    }
}

/// A null terminated UTF-16 buffer.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How wide a piece of text is, in the given font.
    fn text_width(dc: HDC, text: &str, font: HFONT) -> i32 {
        let buffer: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        if !buffer.is_empty() {
            let old = unsafe { SelectObject(dc, font.into()) };
            unsafe {
                let _ = GetTextExtentPoint32W(dc, &buffer, &mut size);
            }
            let _ = unsafe { SelectObject(dc, old) };
        }
        size.cx
    }

    /// The boost mode has six chips, and they have to fit on their card
    /// without running off the bottom of it.
    ///
    /// The card is one hundred pixels high, and the title takes the top of
    /// it, so there is room for two rows of chips and no more.
    #[test]
    fn the_boost_mode_chips_fit_on_their_card() {
        unsafe {
            let dc = GetDC(None);
            let font = font(-13, 400);
            let inner = CONTROL_CARD_WIDTH - 24;

            let mut rows = 1;
            let mut cursor = 0;
            for mode in BoostMode::ON {
                let width = chip_width(dc, mode.label(), font);
                if cursor + width > inner && cursor > 0 {
                    rows += 1;
                    cursor = 0;
                }
                cursor += width + CHIP_GAP;
            }

            let _ = ReleaseDC(None, dc);
            let _ = DeleteObject(font.into());

            assert_eq!(rows, 2, "the boost mode chips do not fit on one card");
        }
    }

    /// The caption of the boost mode card has to fit beside the card's
    /// title, or the two would run into each other.
    ///
    /// The longest of the mode names is "Efficient Aggressive At
    /// Guaranteed", and the longest of the titles is "Sustained limit".
    #[test]
    fn the_caption_fits_beside_the_card_title() {
        unsafe {
            let dc = GetDC(None);
            let title_font = font(-13, 600);
            let caption_font = font(-12, 400);
            let inner = CONTROL_CARD_WIDTH - 24;

            let mut worst = 0;
            for mode in BoostMode::ALL {
                let title = text_width(dc, "Boost mode", title_font);
                let caption = text_width(dc, mode.full_name(), caption_font);
                worst = worst.max(title + caption);
            }

            let _ = ReleaseDC(None, dc);
            let _ = DeleteObject(title_font.into());
            let _ = DeleteObject(caption_font.into());

            assert!(
                worst <= inner,
                "the title and the caption need {worst} px of the {inner} px they have"
            );
        }
    }

    /// With the boost switched off there is no mode in use, so the card says
    /// so rather than showing the mode the machine had before.
    #[test]
    fn the_boost_mode_card_says_off_when_the_burst_is_off() {
        let mode = shown_boost_mode(
            BurstChoice::Off,
            Some(BoostMode::EfficientEnabled),
            Some(BoostMode::Aggressive),
        );
        assert_eq!(mode, Some(BoostMode::Disabled));
    }

    /// With the boost on, the mode the user has just chosen is shown first,
    /// so that the panel says the change is on its way.
    #[test]
    fn the_boost_mode_card_shows_the_chosen_mode_first() {
        let mode = shown_boost_mode(
            BurstChoice::Window(28),
            Some(BoostMode::EfficientEnabled),
            Some(BoostMode::Aggressive),
        );
        assert_eq!(mode, Some(BoostMode::EfficientEnabled));
    }

    /// With no choice pending, the machine's own mode is shown.
    #[test]
    fn the_boost_mode_card_shows_the_machine_mode_when_nothing_is_pending() {
        let mode = shown_boost_mode(BurstChoice::Window(28), None, Some(BoostMode::Aggressive));
        assert_eq!(mode, Some(BoostMode::Aggressive));
    }
}
