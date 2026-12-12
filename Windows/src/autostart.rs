//! Opening at sign-in, as the Mac host's "Open at Login": a scheduled task that starts the host in the user's desktop
//! when they sign in, elevated, since enabling the virtual display adapter takes an administrator. Making or removing
//! the task takes one too, which Windows asks for when the host doesn't run as one.

use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{IsUserAnAdmin, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};

/// The task's name in Task Scheduler.
const TASK: &str = "Pinnace Host";

/// The argument the task starts the host with: in the tray, its panel closed.
pub const IN_BACKGROUND: &str = "--background";

/// Whether the host opens at sign-in.
pub fn is_on() -> bool {
    Command::new("schtasks")
        .raw_arg(format!("/query /tn \"{TASK}\""))
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Has the host open at sign-in, or no longer. Slow, and may wait for the person to approve it: call off the UI.
pub fn set(on: bool) -> anyhow::Result<()> {
    let arguments = if on {
        let program = std::env::current_exe()?;
        let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            (Ok(domain), Ok(name)) => format!("{domain}\\{name}"),
            (_, Ok(name)) => name,
            _ => anyhow::bail!("no signed-in user"),
        };
        format!(
            "/create /tn \"{TASK}\" /tr \"\\\"{}\\\" {IN_BACKGROUND}\" /sc onlogon /ru \"{user}\" /it /rl highest /f",
            program.display()
        )
    } else {
        format!("/delete /tn \"{TASK}\" /f")
    };
    // SAFETY: a plain query.
    let code = if unsafe { IsUserAnAdmin() }.as_bool() { run(&arguments)? } else { run_as_administrator(&arguments)? };
    if code != 0 {
        anyhow::bail!("Task Scheduler said {code}");
    }
    log::info!("{}", if on { "The host opens at sign-in" } else { "The host no longer opens at sign-in" });
    Ok(())
}

fn run(arguments: &str) -> anyhow::Result<u32> {
    let status = Command::new("schtasks").raw_arg(arguments).creation_flags(CREATE_NO_WINDOW.0).status()?;
    Ok(status.code().unwrap_or(1) as u32)
}

/// Runs `schtasks` with `arguments` as an administrator, which Windows asks the person to approve.
fn run_as_administrator(arguments: &str) -> anyhow::Result<u32> {
    let parameters = HSTRING::from(arguments);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: w!("schtasks.exe"),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points at live for the call; the process handle it returns is closed here.
    unsafe {
        ShellExecuteExW(&mut info).map_err(|error| anyhow::anyhow!("not approved: {}", error.message()))?;
        let process = info.hProcess;
        if process.is_invalid() {
            anyhow::bail!("Task Scheduler didn't start");
        }
        let waited = WaitForSingleObject(process, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        if waited != WAIT_OBJECT_0 {
            anyhow::bail!("Task Scheduler didn't finish");
        }
        Ok(code)
    }
}

/// Whether the host runs as an administrator, which enabling the virtual display adapter takes.
pub fn is_elevated() -> bool {
    // SAFETY: a plain query.
    unsafe { IsUserAnAdmin() }.as_bool()
}
