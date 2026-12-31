//! UAC's prompt, in which a person lets a program change the PC. Windows shows it on the PC's primary monitor, on the
//! secure desktop unless set otherwise (see `input_desktop`), and puts it back there when it is moved. So the phone is
//! told what it says and shows a card of its own, whose yes presses the prompt's.

use windows::Win32::Foundation::{HANDLE, HWND, STILL_ACTIVE};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Threading::GetExitCodeProcess;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, TreeScope_Subtree,
    UIA_EditControlTypeId, UIA_HyperlinkControlTypeId, UIA_InvokePatternId, UIA_TextControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
use windows::core::Owned;

use crate::hardware::Com;
use crate::menus::{control_type, name};
use crate::{input_desktop, launcher};

pub struct Prompt {
    window: isize,
    /// `consent.exe`, which runs once for each prompt and ends with its answer.
    process: Owned<HANDLE>,
    /// What it asks, the program that wants to change the PC and who made that, each on a line.
    pub text: String,
}

impl Prompt {
    /// The prompt on the screen now, once it can be read and pressed. None for one that asks for an administrator's
    /// password, as someone who isn't one gets.
    pub fn on_screen() -> Option<Prompt> {
        let (window, pid, text) = input_desktop::there(|| {
            let (window, pid) = launcher::top_windows().into_iter().find_map(|window| {
                // Windows Hello's prompts are of this class too, from another program.
                // SAFETY: a plain query.
                let is_visible = unsafe { IsWindowVisible(window) }.as_bool();
                if !is_visible || launcher::class_name(window) != "Credential Dialog Xaml Host" {
                    return None;
                }
                let pid = launcher::window_pid(window);
                let is_uac = launcher::process_path(pid)?.to_lowercase().ends_with("\\consent.exe");
                is_uac.then_some((window, pid))
            })?;
            let _com = Com::new();
            let elements = elements(window)?;
            yes(&elements)?;
            let names = |kind| elements.iter().filter(move |one| control_type(one) == kind).map(name);
            if names(UIA_EditControlTypeId).next().is_some() {
                return None;
            }
            let links = names(UIA_HyperlinkControlTypeId).collect::<Vec<_>>();
            // The first is the title, which only names UAC, and what a link says is in it as a text too.
            let lines = names(UIA_TextControlTypeId).skip(1).filter(|line| !line.is_empty() && !links.contains(line));
            let text = lines.collect::<Vec<_>>().join("\n");
            // The buttons can be there a moment before the words.
            (!text.is_empty()).then_some((window.0 as isize, pid, text))
        })?;
        Some(Prompt { window, process: launcher::open_process(pid)?, text })
    }

    /// Presses its yes, unless it is gone. What came of it, `answer` says.
    pub fn approve(&self) {
        let window = self.window;
        let pressed = input_desktop::there(move || {
            let _com = Com::new();
            let yes = yes(&elements(HWND(window as *mut _))?)?;
            // SAFETY: a COM call on this thread's apartment.
            unsafe { yes.Invoke() }.ok()
        });
        log::info!("Pressed the UAC prompt's yes: {}", pressed.is_some());
    }

    /// Whether it was allowed, once it is answered.
    pub fn answer(&self) -> Option<bool> {
        let mut code = 0u32;
        // SAFETY: the process is open.
        unsafe { GetExitCodeProcess(*self.process, &mut code) }.ok()?;
        (code != STILL_ACTIVE.0 as u32).then_some(code == 0)
    }
}

/// What is in `window`, in the order it reads. For a thread on the window's desktop, with COM.
fn elements(window: HWND) -> Option<Vec<IUIAutomationElement>> {
    // SAFETY: COM calls on this thread's apartment, on a window that may be gone, which then fail.
    unsafe {
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let everything = automation.CreateTrueCondition().ok()?;
        let found = automation.ElementFromHandle(window).ok()?.FindAll(TreeScope_Subtree, &everything).ok()?;
        (0..found.Length().ok()?).map(|index| found.GetElement(index).ok()).collect()
    }
}

/// The button that allows it.
fn yes(elements: &[IUIAutomationElement]) -> Option<IUIAutomationInvokePattern> {
    // SAFETY: COM calls on the elements' apartment.
    unsafe {
        let button = elements.iter().find(|one| one.CurrentAutomationId().is_ok_and(|id| id == "OkButton"))?;
        button.GetCurrentPatternAs(UIA_InvokePatternId).ok()
    }
}
