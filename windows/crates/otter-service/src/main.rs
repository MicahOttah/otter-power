//! Otter Power helper service: the privileged half of the Windows port.
//!
//! Runs as LocalSystem and exposes a named pipe. The unprivileged tray app talks to it
//! over `\\.\pipe\otter-power` and never needs to elevate.

mod backend;
mod boost;
mod dcm;
mod epp;
mod gpu;
mod ipf;
mod pipe;
mod power;
mod powrprof;
mod psu;
mod rtd3;
mod sensors;
mod util;
mod wmi;
mod xtu;

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_POWEREVENT, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_POWEREVENT,
    SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW,
};
use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};

/// The service name the installer registers.
pub const SERVICE_NAME: &str = "OtterPowerHelper";

/// The handle the SCM was given, so that the control handler can report the
/// state. The handler is called by the SCM on a thread of its own, and the
/// handle is not handed to it, so it is kept here.
static STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);

/// The status handle, as the SCM gave it.
fn status_handle() -> SERVICE_STATUS_HANDLE {
    SERVICE_STATUS_HANDLE(STATUS_HANDLE.load(Ordering::SeqCst) as *mut c_void)
}

/// Entry point.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--probe") => probe(),
        Some("--rtd3") => watch_rtd3(),
        Some("--console") => {
            std::thread::spawn(|| loop {
                crate::backend::refresh();
                std::thread::sleep(std::time::Duration::from_secs(1));
            });
            if let Err(e) = pipe::run() {
                eprintln!("pipe server failed: {e}");
                std::process::exit(1);
            }
        }
        Some("--service") => run_as_service(),
        _ => {
            println!("otter-powerd: privileged helper for Otter Power");
            println!();
            println!("usage:");
            println!("  otter-powerd --probe      show what this machine supports");
            println!("  otter-powerd --rtd3       watch the GPU's runtime suspend state");
            println!("  otter-powerd --console    run the pipe server in the foreground");
            println!("  otter-powerd --service    run as a Windows service");
        }
    }
}

/// Watch what the NVIDIA driver says about the GPU's sleep state.
///
/// The driver writes an event when the card enters or leaves RTD3, and that
/// is the closest thing Windows has to the runtime power state Linux exposes.
/// This prints what the driver last said, once a second, so that it can be
/// watched.
fn watch_rtd3() {
    for _ in 0..10 {
        let start = std::time::Instant::now();
        let state = crate::rtd3::state();
        println!("{:?}  ({} ms)", state, start.elapsed().as_millis());
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Print what the backends can do on this machine.
fn probe() {
    println!("--- Dell BIOS attributes (DCMS) ---");
    match dcm::read_attributes() {
        Ok(attributes) => {
            for attribute in &attributes {
                println!(
                    "  {:<24} = {:<18} options: {}",
                    attribute.name,
                    attribute.current.clone().unwrap_or_else(|| "-".into()),
                    attribute.possible.join(", ")
                );
            }
        }
        Err(e) => println!("  failed: {e}"),
    }

    println!();
    println!("--- GPU ---");
    match gpu::query() {
        Ok(state) => {
            println!("  name          : {:?}", state.name);
            println!("  temp / power  : {:?} C / {:?} W", state.temp_c, state.power_w);
            println!("  limit (now)   : {:?} W", state.power_limit_w);
            println!("  limit (max)   : {:?} W", state.power_limit_max_w);
            println!("  max clock     : {:?} MHz", state.max_clock_mhz);
            println!("  current clock : {:?} MHz", state.locked_clock_mhz);
        }
        Err(e) => println!("  failed: {e}"),
    }
    if std::env::var_os("OTTER_DEBUG_GPU").is_some() {
        match crate::util::run(
            r"C:\Windows\System32\nvidia-smi.exe",
            &[
                "--query-gpu=name,temperature.gpu,power.draw,utilization.gpu,memory.used,memory.total,power.limit,power.default_limit,power.max_limit,clocks.max.graphics,clocks.gr",
                "--format=csv,noheader,nounits",
            ],
        ) {
            Ok(output) => println!("  raw           : {:?}", output.stdout),
            Err(e) => println!("  raw failed    : {e}"),
        }
    }
    match gpu::supported_clocks() {
        Ok(clocks) => println!("  lockable clocks: {clocks:?}"),
        Err(e) => println!("  supported clocks failed: {e}"),
    }

    println!();
    println!("--- Processor ---");
    let processor = sensors::processor();
    println!("  name          : {}", processor.name);
    println!(
        "  cores / threads: {} / {}",
        processor.cores, processor.logical
    );
    println!(
        "  clock         : {} MHz (max {} MHz)",
        processor.current_clock_mhz, processor.max_clock_mhz
    );
    println!("  limit flags   : {}", processor.limit_flags);
    println!("  NVMe temp     : {:?}", sensors::nvme_temperature());

    println!();
    println!("--- Power ---");
    let source = power::read();
    println!("  on mains      : {}", source.on_mains);
    println!("  status        : {:?}", source.battery_status);
    println!("  charge        : {:?}%", source.charge_pct);
    println!("  flow          : {:?} W", source.battery_w);

    println!();
    println!("--- Intel IPF / XTU ---");
    let location = ipf::locate();
    println!("  client proxy  : {:?}", location.client_proxy);
    println!("  core proxy    : {:?}", location.core_proxy);
    println!("  XTU           : {:?}", location.xtu);

    println!();
    println!("--- Energy performance preference ---");
    match crate::epp::read_percent() {
        Ok(percent) => println!("  PERFEPP       : {percent}%"),
        Err(e) => println!("  unavailable   : {e}"),
    }

    println!();
    println!("--- Intel XTU controls ---");
    match crate::xtu::read() {
        Ok(state) => {
            println!("  limits        : {:?}", state.limits);
            println!("  PL2           : {:?} W", state.pl2_watts);
            println!("  package temp  : {:?} C", state.package_temp_c);
            println!("  package watts : {:?} W", state.package_watts);
            println!("  throttling    : {}", state.throttling);
            println!("  throttle events: {}", state.throttle_events);
            for note in &state.notes {
                println!("  note          : {note}");
            }
        }
        Err(e) => println!("  unavailable   : {e}"),
    }
}

/// Run as a Windows service.
fn run_as_service() {
    let name = wide(SERVICE_NAME);
    let entry = SERVICE_TABLE_ENTRYW {
        lpServiceName: PWSTR(name.as_ptr() as *mut u16),
        lpServiceProc: Some(service_main),
    };

    unsafe {
        if let Err(e) = StartServiceCtrlDispatcherW(&entry) {
            eprintln!("StartServiceCtrlDispatcherW failed: {e}");
            std::process::exit(1);
        }
    }
}

/// The service's start routine, called by the SCM.
unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    let Ok(status_handle) = RegisterServiceCtrlHandlerExW(
        PCWSTR::from_raw(name.as_ptr()),
        Some(control_handler),
        None,
    ) else {
        return;
    };
    STATUS_HANDLE.store(status_handle.0 as usize, Ordering::SeqCst);

    report(status_handle, SERVICE_START_PENDING);
    let worker = std::thread::spawn(|| {
        if let Err(e) = pipe::run() {
            eprintln!("pipe server failed: {e}");
        }
    });
    report(status_handle, SERVICE_RUNNING);

    // Keep the readings up to date in the background.
    //
    // Reading the CPU through XTU and the BIOS through WMI takes seconds. The
    // pipe answers with the last reading instead, so that the panel never has
    // to wait for the machine.
    std::thread::spawn(|| loop {
        crate::backend::refresh();
        std::thread::sleep(std::time::Duration::from_secs(1));
    });

    // Apply whatever was chosen last time. Doing it here rather than waiting for
    // a logon means the machine comes back from a restart in the state the user
    // left it in.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let notes = crate::backend::reapply();
        for note in notes {
            eprintln!("reapply: {note}");
        }
    });

    // The pipe server never returns; the process is stopped by the SCM.
    let _ = worker.join();
    report(status_handle, SERVICE_STOPPED);
}

/// The layout of the structure Windows passes with a power event.
#[repr(C)]
struct PowerEventParameters {
    power_event: u32,
    flags: u32,
}

/// The SCM's control handler.
unsafe extern "system" fn control_handler(
    control: u32,
    _event_type: u32,
    event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    if control == SERVICE_CONTROL_STOP {
        // The service has to say that it is stopping, and then that it has
        // stopped, before the process ends. If it just ends, the SCM takes it
        // for a crash: it writes "terminated unexpectedly" to the log and
        // waits a minute before it starts the service again.
        let handle = status_handle();
        report(handle, SERVICE_STOP_PENDING);
        // The handle is a pointer, which cannot be moved between threads, so
        // it travels as the number behind it.
        let raw = handle.0 as usize;
        std::thread::spawn(move || {
            // A moment, so that the SCM has the "stopping" state before the
            // "stopped" one.
            std::thread::sleep(std::time::Duration::from_millis(500));
            report(SERVICE_STATUS_HANDLE(raw as *mut c_void), SERVICE_STOPPED);
            std::process::exit(0);
        });
        return 0;
    }
    if control == SERVICE_CONTROL_POWEREVENT && !event_data.is_null() {
        let parameters = &*(event_data as *const PowerEventParameters);
        match parameters.power_event {
            PBT_APMRESUMEAUTOMATIC => {
                // The machine has come back from sleep. Put the saved choices
                // back, the way the Linux user service did.
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let notes = crate::backend::reapply();
                    for note in notes {
                        eprintln!("reapply after resume: {note}");
                    }
                });
            }
            PBT_APMSUSPEND => {
                // Nothing to do on the way down: the firmware keeps the limits
                // while the machine sleeps.
            }
            _ => {}
        }
    }
    0
}

/// Tell the SCM what state the service is in.
fn report(handle: SERVICE_STATUS_HANDLE, state: SERVICE_STATUS_CURRENT_STATE) {
    let status = SERVICE_STATUS {
        dwServiceType: windows::Win32::System::Services::SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        // A stopped service accepts nothing.
        dwControlsAccepted: if state == SERVICE_STOPPED {
            0
        } else {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_POWEREVENT
        },
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        // How long the stop is expected to take.
        dwWaitHint: if state == SERVICE_STOP_PENDING { 5_000 } else { 0 },
    };
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}

/// A null terminated UTF-16 buffer.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
