//! Otter Power for Windows: the tray applet.
//!
//! The applet is unprivileged. It shows a tray icon, and opens a panel with the
//! same knobs the Linux plasmoid had. Everything that needs Administrator
//! rights happens in the helper service, which this applet talks to over a
//! named pipe.

// A tray applet has no console. Without this a black window opens behind the
// icon every time the applet starts.
#![windows_subsystem = "windows"]

mod client;
mod icon;
mod panel;

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Mutex;

use otter_core::model::{BoostMode, Epp, PowerLimits, Profile, Snapshot};
use otter_core::proto::{Capabilities, Request, Response};
use otter_core::settings::PanelText;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SystemParametersInfoW, TrackPopupMenu, TranslateMessage, HCURSOR, HICON, IDC_ARROW,
    IDI_APPLICATION, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MF_SEPARATOR, MF_STRING, MSG,
    SPI_GETWORKAREA, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSEXW, WS_POPUP,
};

/// The tray window's class.
const CLASS_NAME: &str = "OtterPowerTray";

/// The identifier of the tray icon.
const ICON_ID: u32 = 1;

/// The message the shell sends when the icon is clicked.
const WM_TRAY: u32 = 0x8001;

/// The message the worker posts when it has something to show.
const WM_UPDATE: u32 = 0x8002;

/// The timer that refreshes the readings.
const TIMER_REFRESH: usize = 1;

/// How often the readings are refreshed, in milliseconds.
const REFRESH_INTERVAL: u32 = 2000;

/// Menu commands.
const CMD_PANEL: usize = 1000;
const CMD_REFRESH: usize = 1001;
const CMD_ABOUT: usize = 1200;
const CMD_EXIT: usize = 1300;

/// The pointer to the live application, so the window procedure can find it.
static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());

/// The work the worker has to do.
enum Work {
    /// Read the machine again.
    ///
    /// `gpu` says whether the GPU's readings are wanted as well. They are
    /// only wanted while the panel is showing them: the card spends most of
    /// its time asleep, and waking it up for readings nobody looks at is what
    /// stops it sleeping.
    ///
    /// `force` asks for the GPU's readings even when the card is asleep. It
    /// is what the panel's own refresh button does.
    Refresh { gpu: bool, force: bool },
    /// Switch the platform profile.
    SetProfile(Profile),
    /// Set the energy performance preference.
    SetEpp(Epp),
    /// Set the sustained power limit and the burst window.
    SetLimits(PowerLimits),
    /// Set how eagerly the processor uses its boost.
    SetBoostMode(BoostMode),
    /// Apply the saved settings again.
    Reapply,
}

/// What the worker brings back to the user interface.
struct Update {
    snapshot: Option<Snapshot>,
    /// What the machine can do, if the question could be answered.
    ///
    /// The answer is kept when it cannot be had, so that a reading that runs
    /// into a busy service does not take the choices off the panel.
    capabilities: Option<Capabilities>,
    /// The helper service could not be reached.
    service_error: Option<String>,
    /// The change that was asked for did not work.
    action_error: Option<String>,
    /// Which change did not work, so that the panel can take it back.
    failed: Option<panel::Failed>,
    /// What was changed, said back to the user when it worked.
    done: Option<String>,
    /// What the worker was doing, so that the panel can stop saying it is
    /// waiting for that and nothing else.
    finished: Option<panel::Busy>,
}

/// Where the worker leaves its answer.
static UPDATE: Mutex<Option<Update>> = Mutex::new(None);

/// The application state.
struct App {
    hwnd: HWND,
    panel: Box<panel::Panel>,
    icon: HICON,
    snapshot: Option<Snapshot>,
    capabilities: Capabilities,
    /// Why the helper service could not be reached, if it could not.
    service_error: Option<String>,
    /// The last change that did not work.
    action_error: Option<String>,
    /// The message Windows sends when the taskbar is rebuilt.
    taskbar_created: u32,
    /// Where the jobs for the worker go.
    work: SyncSender<Work>,
}

fn main() {
    unsafe {
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map(|module| HINSTANCE(module.0))
            .unwrap_or(HINSTANCE(std::ptr::null_mut()));

        let app = match App::create(instance) {
            Ok(app) => app,
            Err(e) => {
                // There is no console to write to, so the problem is put in a
                // box the user can see.
                MessageBoxW(
                    None,
                    PCWSTR::from_raw(wide(&e).as_ptr()),
                    PCWSTR::from_raw(wide("Otter Power").as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
        };
        APP.store(Box::into_raw(app), Ordering::Release);

        let mut message = MSG::default();
        loop {
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

impl App {
    /// Create the tray window, the panel and the tray icon.
    unsafe fn create(instance: HINSTANCE) -> Result<Box<App>, String> {
        register_class(instance)?;

        // Everything that talks to the helper service happens on the worker
        // thread. A call can take seconds (the first one certainly does), and
        // the window has to keep answering the mouse throughout.
        let (work, jobs) = sync_channel::<Work>(64);

        let class = wide(CLASS_NAME);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::from_raw(wide("Otter Power").as_ptr()),
            WINDOW_STYLE(WS_POPUP.0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|e| format!("could not create the tray window: {e}"))?;

        let panel = panel::Panel::create(instance, hwnd, work.clone())?;

        let icon = icon::load().unwrap_or_else(|| {
            LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON(std::ptr::null_mut()))
        });

        let taskbar_created =
            RegisterWindowMessageW(PCWSTR::from_raw(wide("TaskbarCreated").as_ptr()));

        let app = Box::new(App {
            hwnd,
            panel,
            icon,
            snapshot: None,
            capabilities: Capabilities::default(),
            service_error: None,
            action_error: None,
            taskbar_created,
            work,
        });
        let app = Box::into_raw(app);
        (*app).add_icon();

        spawn_worker(hwnd, jobs);

        // The first reading, so the tooltip is right straight away.
        let _ = (*app).work.try_send(Work::Refresh {
            gpu: false,
            force: false,
        });

        // Keep the readings up to date.
        let _ = SetTimer(Some(hwnd), TIMER_REFRESH, REFRESH_INTERVAL, None);

        Ok(Box::from_raw(app))
    }

    /// Put the icon in the notification area.
    unsafe fn add_icon(&self) {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        copy_wide(&mut data.szTip, "Otter Power");
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
    }

    /// Take the icon back out of the notification area.
    unsafe fn remove_icon(&self) {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }

    /// Ask the worker to read the machine again.
    ///
    /// The GPU is only read while the panel is showing it. The card is asleep
    /// most of the time, and every reading wakes it up again.
    fn refresh(&self) {
        let _ = self
            .work
            .try_send(Work::Refresh {
                gpu: self.panel.is_visible(),
                force: false,
            });
    }

    /// Take what the worker brought back and show it.
    unsafe fn apply_update(&mut self) {
        let update = UPDATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(update) = update else {
            return;
        };
        if let Some(snapshot) = update.snapshot {
            self.snapshot = Some(snapshot);
        }
        if let Some(capabilities) = update.capabilities {
            self.capabilities = capabilities;
        }
        self.service_error = update.service_error;
        self.action_error = update.action_error;
        if let Some(failed) = update.failed {
            // The machine refused the change, so the panel must stop showing
            // it as if it had been made.
            self.panel.forget(failed);
        }
        if let Some(finished) = update.finished {
            // The work is done, one way or the other. The panel stops saying
            // that it is working on it, but only if it is the work it was
            // waiting for: the readings are read again every couple of
            // seconds, and that must not stop a setting from being written.
            if self.panel.is_busy(finished) {
                self.panel.set_busy(None);
            }
            if finished == panel::Busy::Writing {
                self.panel.set_done(update.done.clone());
            }
        }

        // The panel is updated even when there is no reading.
        //
        // A panel with nothing on it and no explanation looks the same as a
        // panel that is broken, and the usual reason for there being no
        // reading is that the helper service is not running, which is
        // exactly what the user needs to be told.
        let snapshot = self.snapshot.clone().unwrap_or_default();
        self.panel.set_snapshot(snapshot.clone());
        self.panel.set_message(self.message());
        self.panel.update(&snapshot, &self.capabilities);
        self.update_tip(&snapshot);
    }

    /// What should be said at the top of the notes.
    ///
    /// A change that did not work is the more urgent of the two, so it comes
    /// first.
    fn message(&self) -> Option<String> {
        match (&self.action_error, &self.service_error) {
            (Some(action), _) => Some(action.clone()),
            (None, Some(service)) => Some(service.clone()),
            (None, None) => None,
        }
    }

    /// Update the tooltip.
    unsafe fn update_tip(&self, snapshot: &Snapshot) {
        let mode = PanelText::load();

        let profile = match snapshot.profile {
            Some(profile) => profile.label().to_string(),
            None => "unknown".to_string(),
        };
        let mut second = String::new();
        match mode {
            PanelText::Off => {}
            PanelText::CpuTemp => {
                if let Some(value) = snapshot.temps.cpu {
                    second = format!("CPU {value:.0} °C");
                }
            }
            PanelText::PackagePower => {
                if let Some(value) = snapshot.package_watts {
                    second = format!("{value:.0} W");
                }
            }
            PanelText::Both => {
                if let Some(value) = snapshot.temps.cpu {
                    second = format!("CPU {value:.0} °C");
                }
                if let Some(value) = snapshot.package_watts {
                    if !second.is_empty() {
                        second.push_str("  |  ");
                    }
                    second.push_str(&format!("{value:.0} W"));
                }
            }
        }

        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        let tip = if second.is_empty() {
            format!("Otter Power: {profile}")
        } else {
            format!("Otter Power: {profile}\r\n{second}")
        };
        copy_wide(&mut data.szTip, &tip);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }

    /// Show the panel above the mouse, or hide it if it is already there.
    unsafe fn show_panel(&mut self) {
        if self.panel.is_visible() {
            self.panel.hide();
            return;
        }
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let work = work_area();
        let x = (point.x - panel::WIDTH / 2).clamp(work.left, (work.right - panel::WIDTH).max(work.left));
        let y = (point.y - panel::HEIGHT - 8).max(work.top);
        self.panel.show_at(x, y);
        // The panel is showing the GPU now, so its readings are wanted.
        self.refresh();
    }

    /// Show the menu next to the mouse.
    unsafe fn show_menu(&self) {
        let menu = match CreatePopupMenu() {
            Ok(menu) => menu,
            Err(_) => return,
        };
        let _ = AppendMenuW(menu, MF_STRING, CMD_PANEL, PCWSTR::from_raw(wide("Open panel").as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, PCWSTR::from_raw(wide("Refresh").as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_ABOUT, PCWSTR::from_raw(wide("About").as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, PCWSTR::from_raw(wide("Exit").as_ptr()));

        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        // The menu only stays open while this window has the foreground.
        let _ = SetForegroundWindow(self.hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            point.x,
            point.y,
            Some(0),
            self.hwnd,
            None,
        );
        let _ = PostMessageW(Some(self.hwnd), 0, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }

    /// Handle a menu command.
    unsafe fn on_command(&mut self, command: usize) {
        match command {
            CMD_PANEL => self.show_panel(),
            CMD_REFRESH => self.refresh(),
            CMD_ABOUT => self.show_about(),
            CMD_EXIT => {
                self.remove_icon();
                PostQuitMessage(0);
            }
            _ => {}
        }
    }

    /// Show the about box.
    unsafe fn show_about(&self) {
        let text = "Otter Power for Windows\r\n\r\n\
                    A port of the Otter Power KDE applet.\r\n\r\n\
                    Platform profile: Dell BIOS ThermalManagement\r\n\
                    CPU power limits: Intel XTU\r\n\
                    Energy performance preference: the Windows power plan\r\n\
                    GPU: nvidia-smi";
        MessageBoxW(
            Some(self.hwnd),
            PCWSTR::from_raw(wide(text).as_ptr()),
            PCWSTR::from_raw(wide("Otter Power").as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// The thread that talks to the helper service.
///
/// Everything the pipe does takes time (the first call can take seconds), so
/// it all happens here rather than on the thread that draws the window. The
/// answer is left in a slot and a message is posted, so that the window picks
/// it up on its own thread.
fn spawn_worker(hwnd: HWND, jobs: Receiver<Work>) {
    // The window handle is not safe to move between threads, so it is carried
    // as a number and put back together on the other side.
    let address = hwnd.0 as usize;
    std::thread::spawn(move || {
        let hwnd = HWND(address as *mut std::ffi::c_void);
        while let Ok(job) = jobs.recv() {
            let update = run(job);
            if let Ok(mut slot) = UPDATE.lock() {
                *slot = Some(update);
            }
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_UPDATE, WPARAM(0), LPARAM(0));
            }
        }
    });
}

/// Do one job and read the machine afterwards, so that the panel shows what
/// really happened rather than what was asked for.
fn run(job: Work) -> Update {
    let mut action_error = None;

    // Whether the GPU's readings are wanted. They are only wanted while the
    // panel is showing them.
    let (want_gpu, want_force) = match &job {
        Work::Refresh { gpu, force } => (*gpu, *force),
        _ => (false, false),
    };

    // The fourth part says what the panel is waiting for, so that the panel
    // can stop saying it is working on that and nothing else.
    let (request, failed, description, finished) = match job {
        Work::Refresh { .. } => (None, None, None, Some(panel::Busy::Reading)),
        Work::SetProfile(profile) => (
            Some(Request::SetProfile { profile }),
            Some(panel::Failed::Profile),
            Some(format!("the platform profile is {}", profile.label())),
            Some(panel::Busy::Writing),
        ),
        Work::SetEpp(epp) => (
            Some(Request::SetEpp { epp }),
            Some(panel::Failed::Epp),
            Some(format!("the energy preference is {}", epp.label())),
            Some(panel::Busy::Writing),
        ),
        Work::SetLimits(limits) => (
            Some(Request::SetPowerLimits { limits }),
            Some(panel::Failed::Limits),
            Some(if limits.burst {
                format!(
                    "the sustained limit is {} W and the burst window is {} s",
                    limits.pl1_watts, limits.window_s
                )
            } else {
                format!(
                    "the sustained limit is {} W and the boost is off",
                    limits.pl1_watts
                )
            }),
            Some(panel::Busy::Writing),
        ),
        Work::SetBoostMode(mode) => (
            Some(Request::SetBoostMode { mode }),
            Some(panel::Failed::BoostMode),
            Some(format!("the boost mode is {}", mode.full_name())),
            Some(panel::Busy::Writing),
        ),
        Work::Reapply => (
            Some(Request::Reapply),
            None,
            Some("the saved settings have been applied".to_string()),
            Some(panel::Busy::Writing),
        ),
    };

    let mut failed = failed;
    let mut done = None;
    if let Some(request) = request {
        match client::send(&request) {
            Ok(Response::Ok) => {
                // The change worked, so there is nothing to take back.
                failed = None;
                done = description;
            }
            Ok(Response::Error { message }) => action_error = Some(message),
            Ok(_) => {}
            Err(e) => action_error = Some(e),
        }
    }

    let mut snapshot = None;
    let mut service_error = None;
    match client::send(&Request::Snapshot {
        gpu: want_gpu,
        force: want_force,
    }) {
        Ok(Response::Snapshot(value)) => snapshot = Some(*value),
        Ok(_) => {}
        Err(e) => service_error = Some(e),
    }

    // What the machine can do. The answer is left out when it cannot be had,
    // so that the panel keeps the choices it already had rather than taking
    // them off for a moment. A failure is reported rather than swallowed:
    // a silent failure here is what emptied the panel of its cards.
    let mut capabilities = None;
    if service_error.is_none() {
        match client::send(&Request::Capabilities) {
            Ok(Response::Capabilities(value)) => capabilities = Some(*value),
            Ok(_) => {}
            Err(e) => service_error = Some(e),
        }
    }

    Update {
        snapshot,
        capabilities,
        service_error,
        action_error,
        failed,
        done,
        finished,
    }
}

/// The tray window's procedure.
unsafe extern "system" fn tray_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let app = APP.load(Ordering::Acquire);
    if app.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        WM_TRAY => {
            // The low word of the parameter is the mouse message.
            match (lparam.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => (*app).show_panel(),
                WM_RBUTTONUP | WM_CONTEXTMENU => (*app).show_menu(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            (*app).on_command((wparam.0 & 0xFFFF) as usize);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_REFRESH {
                (*app).refresh();
            }
            LRESULT(0)
        }
        WM_UPDATE => {
            (*app).apply_update();
            LRESULT(0)
        }
        WM_DESTROY => {
            (*app).remove_icon();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            if (*app).taskbar_created != 0 && msg == (*app).taskbar_created {
                (*app).add_icon();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

/// Register the tray window's class.
unsafe fn register_class(instance: HINSTANCE) -> Result<(), String> {
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
        lpfnWndProc: Some(tray_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON(std::ptr::null_mut())),
        hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, IDC_ARROW)
            .unwrap_or(HCURSOR(std::ptr::null_mut())),
        hbrBackground: windows::Win32::Graphics::Gdi::GetSysColorBrush(
            windows::Win32::Graphics::Gdi::COLOR_BTNFACE,
        ),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR::from_raw(wide(CLASS_NAME).as_ptr()),
        hIconSm: HICON(std::ptr::null_mut()),
    };
    if RegisterClassExW(&class) == 0 {
        return Err("could not register the tray window class".to_string());
    }
    Ok(())
}

/// The area of the screen that the taskbar is not covering.
unsafe fn work_area() -> RECT {
    let mut rect = RECT::default();
    if SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut rect as *mut RECT as *mut std::ffi::c_void),
        windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
    {
        return rect;
    }
    RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

/// Copy a string into a fixed size UTF-16 buffer.
fn copy_wide(buffer: &mut [u16], text: &str) {
    for slot in buffer.iter_mut() {
        *slot = 0;
    }
    for (index, unit) in text.encode_utf16().take(buffer.len() - 1).enumerate() {
        buffer[index] = unit;
    }
}

/// A null terminated UTF-16 buffer.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
