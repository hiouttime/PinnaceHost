//! The front app's menu bar (feature `menuBar`), as the Mac host's `MenuBarReader` reads a Mac app's.
//!
//! A classic Windows program's menu bar is a menu the system keeps for its window: it is read whole, submenus too,
//! without opening anything at the PC, and an item is chosen by sending its command, as a click does. Newer apps draw
//! their own menu bar (Notepad on Windows 11, WPF and WinUI apps), which UI Automation reaches: a menu is read by opening
//! it, as a click would at the PC, then closed again.
//!
//! Shortcuts are written as a Mac shows them, with ⌘ for Ctrl, which is what a Mac's or an iPhone's ⌘ comes to a PC as.
//!
//! The functions here use COM: call them on a thread that initialized it.

use std::time::{Duration, Instant};

use pinnace_protocol::codec::{Failure, MenuItem};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState_Collapsed, ExpandCollapseState_LeafNode, IUIAutomation, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, ToggleState_On, TreeScope_Children,
    TreeScope_Subtree,
    UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
    UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_ProcessIdPropertyId,
    UIA_SelectionItemPatternId, UIA_SeparatorControlTypeId, UIA_TitleBarControlTypeId, UIA_TogglePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMenu, GetMenuItemCount, GetMenuItemInfoW, GetMenuStringW, GetSubMenu, HMENU, MENUITEMINFOW, MF_BYPOSITION,
    MFS_CHECKED, MFS_DISABLED, MFT_RADIOCHECK, MFT_SEPARATOR, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_SUBMENU,
    PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COMMAND, WM_INITMENUPOPUP,
};

/// Submenus deeper than this are sent empty, as on the Mac.
const MAX_DEPTH: usize = 5;
/// Submenus that open only by opening them, through UI Automation, are read this deep.
const MAX_OPENED_DEPTH: usize = 2;
/// How long an opened menu gets to show its items.
const MENU_OPENS: Duration = Duration::from_millis(600);

/// An app's menu bar, either kind.
pub enum Bar {
    /// The system's menu of `window`.
    Classic { window: HWND, menu: HMENU },
    /// A menu bar the app draws, in process `pid`.
    Drawn { bar: IUIAutomationElement, pid: i32 },
}

/// The menu bar of top-level `window`, of either kind; `None` when it has none.
pub fn find(automation: Option<&IUIAutomation>, window: HWND) -> Option<Bar> {
    // SAFETY: plain queries on a window that may be gone, which then answer nothing.
    let menu = unsafe { GetMenu(window) };
    if !menu.is_invalid() && unsafe { GetMenuItemCount(Some(menu)) } > 0 {
        return Some(Bar::Classic { window, menu });
    }
    let automation = automation?;
    let pid = crate::launcher::window_app(window).0 as i32;
    // SAFETY: COM calls on this thread's apartment.
    let root = unsafe { automation.ElementFromHandle(window) }.ok()?;
    // Breadth first, and only so far: a browser's page has thousands of elements, and a menu bar is near the top.
    let mut level = vec![root];
    let mut visited = 0;
    for depth in 0..8 {
        let mut next = Vec::new();
        for element in &level {
            for child in children(automation, element) {
                visited += 1;
                if control_type(&child) == UIA_MenuBarControlTypeId {
                    let items: Vec<String> = menu_items(automation, &child).iter().map(name).collect();
                    // SAFETY: COM calls on this thread's apartment.
                    let id = unsafe { child.CurrentAutomationId() }.map(|id| id.to_string()).unwrap_or_default();
                    log::trace!("Menu bar {id:?} at depth {depth}: {items:?}");
                    if !is_system_menu(element, &child) && !items.is_empty() {
                        return Some(Bar::Drawn { bar: child, pid });
                    }
                }
                next.push(child);
            }
            if visited > 800 {
                log::debug!("No menu bar in the first {visited} elements");
                return None;
            }
        }
        level = next;
    }
    log::debug!("No menu bar in {visited} elements");
    None
}

/// The window's own menu, which every titled window has in its title bar: not the app's.
fn is_system_menu(parent: &IUIAutomationElement, bar: &IUIAutomationElement) -> bool {
    // SAFETY: a COM call on this thread's apartment.
    control_type(parent) == UIA_TitleBarControlTypeId
        || unsafe { bar.CurrentAutomationId() }.is_ok_and(|id| id == "SystemMenuBar")
}

/// The top-level menus' titles.
pub fn titles(automation: Option<&IUIAutomation>, bar: &Bar) -> Vec<String> {
    match bar {
        Bar::Classic { menu, .. } => (0..count(*menu)).map(|position| classic_text(*menu, position).0).collect(),
        Bar::Drawn { bar, .. } => {
            let Some(automation) = automation else { return vec![] };
            menu_items(automation, bar).iter().map(name).collect()
        }
    }
}

/// The items of top-level menu `index`, with their submenus.
pub fn items(automation: Option<&IUIAutomation>, bar: &Bar, index: usize) -> Result<Vec<MenuItem>, Failure> {
    match bar {
        Bar::Classic { window, menu } => {
            if index >= count(*menu) {
                return Err(Failure::Changed {});
            }
            // SAFETY: a plain query.
            let submenu = unsafe { GetSubMenu(*menu, index as i32) };
            if submenu.is_invalid() {
                return Ok(vec![]);
            }
            Ok(classic_items(*window, submenu, index, 1))
        }
        Bar::Drawn { bar, pid } => {
            let automation = automation.ok_or(Failure::NoMenuBar {})?;
            let top = menu_items(automation, bar).into_iter().nth(index).ok_or(Failure::Changed {})?;
            let mut opened = Vec::new();
            let items = open(automation, &top, *pid, &mut opened).map(|items| drawn_items(automation, &items, *pid, 1, &mut opened));
            close(&top);
            items.ok_or(Failure::NotResponding {})
        }
    }
}

/// Chooses the item at `path`: the top-level menu's index, then the item's in each menu on the way down.
pub fn press(automation: Option<&IUIAutomation>, bar: &Bar, path: &[usize]) -> Result<(), Failure> {
    let (&first, rest) = path.split_first().ok_or(Failure::Changed {})?;
    if rest.is_empty() {
        return Err(Failure::Changed {});
    }
    match bar {
        Bar::Classic { window, menu } => {
            let mut menu = *menu;
            let mut position = first;
            for &index in rest {
                if position >= count(menu) {
                    return Err(Failure::Changed {});
                }
                // SAFETY: a plain query.
                menu = unsafe { GetSubMenu(menu, position as i32) };
                if menu.is_invalid() {
                    return Err(Failure::Changed {});
                }
                position = index;
            }
            let info = classic_info(menu, position).ok_or(Failure::Changed {})?;
            // A disabled item does nothing when clicked, so it isn't chosen by posting its command either.
            if info.fType.0 & MFT_SEPARATOR.0 != 0 || !info.hSubMenu.is_invalid() || info.fState.0 & MFS_DISABLED.0 != 0
            {
                return Err(Failure::Changed {});
            }
            // SAFETY: posts the item's command to the window, as choosing it does.
            unsafe { PostMessageW(Some(*window), WM_COMMAND, WPARAM(info.wID as usize), LPARAM(0)) }
                .map_err(|error| Failure::Other { detail: error.to_string() })
        }
        Bar::Drawn { bar, pid } => {
            let automation = automation.ok_or(Failure::NoMenuBar {})?;
            let top = menu_items(automation, bar).into_iter().nth(first).ok_or(Failure::Changed {})?;
            let mut opened = Vec::new();
            let mut item = top.clone();
            for &index in rest {
                let Some(items) = open(automation, &item, *pid, &mut opened) else {
                    close(&top);
                    return Err(Failure::NotResponding {});
                };
                let Some(next) = items.into_iter().nth(index) else {
                    close(&top);
                    return Err(Failure::Changed {});
                };
                item = next;
            }
            if choose(&item) {
                Ok(())
            } else {
                close(&top);
                Err(Failure::Changed {})
            }
        }
    }
}

// MARK: Classic menus

fn count(menu: HMENU) -> usize {
    // SAFETY: a plain query.
    unsafe { GetMenuItemCount(Some(menu)) }.max(0) as usize
}

fn classic_info(menu: HMENU, position: usize) -> Option<MENUITEMINFOW> {
    let mut info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU,
        ..Default::default()
    };
    // SAFETY: `info` is sized and asks for no string.
    unsafe { GetMenuItemInfoW(menu, position as u32, true, &mut info) }.ok()?;
    Some(info)
}

/// An item's title and shortcut, as its text has them: "&Save\tCtrl+S" is "Save" and "⌘S".
fn classic_text(menu: HMENU, position: usize) -> (String, Option<String>) {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer's length bounds what is written.
    let length = unsafe { GetMenuStringW(menu, position as u32, Some(&mut buffer), MF_BYPOSITION) };
    split_text(&String::from_utf16_lossy(&buffer[..length.max(0) as usize]))
}

fn split_text(text: &str) -> (String, Option<String>) {
    let (title, shortcut) = match text.split_once('\t') {
        Some((title, shortcut)) => (title, Some(shortcut)),
        None => (text, None),
    };
    (without_mnemonic(title), shortcut.and_then(mac_shortcut))
}

/// A title without the `&` before its access key; `&&` is a plain `&`.
fn without_mnemonic(title: &str) -> String {
    let mut out = String::new();
    let mut characters = title.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '&' {
            if characters.peek() == Some(&'&') {
                out.push('&');
                characters.next();
            }
            continue;
        }
        out.push(character);
    }
    out
}

fn classic_items(window: HWND, menu: HMENU, index: usize, depth: usize) -> Vec<MenuItem> {
    // The app sets its items' states as the menu opens: it hears that it does, as it would from a click.
    // SAFETY: the message carries the menu's handle, which the system shares between processes.
    unsafe {
        SendMessageTimeoutW(
            window,
            WM_INITMENUPOPUP,
            WPARAM(menu.0 as usize),
            LPARAM(index as isize),
            SMTO_ABORTIFHUNG,
            300,
            None,
        );
    }
    (0..count(menu))
        .map(|position| {
            let Some(info) = classic_info(menu, position) else {
                return MenuItem { title: String::new(), is_enabled: false, mark: None, shortcut: None, submenu: None, icon: None };
            };
            if info.fType.0 & MFT_SEPARATOR.0 != 0 {
                return MenuItem { title: String::new(), is_enabled: false, mark: None, shortcut: None, submenu: None, icon: None };
            }
            let (title, shortcut) = classic_text(menu, position);
            let mark = (info.fState.0 & MFS_CHECKED.0 != 0)
                .then(|| if info.fType.0 & MFT_RADIOCHECK.0 != 0 { "•" } else { "✓" }.to_owned());
            let submenu = (!info.hSubMenu.is_invalid()).then(|| {
                if depth < MAX_DEPTH { classic_items(window, info.hSubMenu, position, depth + 1) } else { vec![] }
            });
            MenuItem { title, is_enabled: info.fState.0 & MFS_DISABLED.0 == 0, mark, shortcut, submenu, icon: None }
        })
        .collect()
}

// MARK: Drawn menus

fn condition(automation: &IUIAutomation, property: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID, value: i32) -> Option<IUIAutomationCondition> {
    // SAFETY: a COM call on this thread's apartment.
    unsafe { automation.CreatePropertyCondition(property, &VARIANT::from(value)) }.ok()
}

fn children(automation: &IUIAutomation, element: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let Ok(all) = automation.CreateTrueCondition() else { return vec![] };
        let Ok(found) = element.FindAll(TreeScope_Children, &all) else { return vec![] };
        let length = found.Length().unwrap_or(0);
        (0..length).filter_map(|index| found.GetElement(index).ok()).collect()
    }
}

pub fn control_type(element: &IUIAutomationElement) -> UIA_CONTROLTYPE_ID {
    // SAFETY: a COM call on this thread's apartment.
    unsafe { element.CurrentControlType() }.unwrap_or_default()
}

pub fn name(element: &IUIAutomationElement) -> String {
    // SAFETY: a COM call on this thread's apartment.
    unsafe { element.CurrentName() }.map(|name| name.to_string()).unwrap_or_default()
}

/// The menu items and separators directly in `element`, without the hidden places a menu keeps for items it may
/// show, such as Notepad's recent files.
fn menu_items(automation: &IUIAutomation, element: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    children(automation, element)
        .into_iter()
        .filter(|child| match control_type(child) {
            kind if kind == UIA_SeparatorControlTypeId => true,
            kind if kind == UIA_MenuItemControlTypeId => !name(child).trim().is_empty(),
            _ => false,
        })
        .collect()
}

fn expand_collapse(element: &IUIAutomationElement) -> Option<IUIAutomationExpandCollapsePattern> {
    // SAFETY: a COM call on this thread's apartment.
    unsafe { element.GetCurrentPatternAs(UIA_ExpandCollapsePatternId) }.ok()
}

fn has_submenu(element: &IUIAutomationElement) -> bool {
    // SAFETY: a COM call on this thread's apartment.
    expand_collapse(element)
        .and_then(|pattern| unsafe { pattern.CurrentExpandCollapseState() }.ok())
        .is_some_and(|state| state != ExpandCollapseState_LeafNode)
}

/// Every menu of process `pid` open now, in any of its top-level windows: its main window, or a popup's own.
fn open_menus(automation: &IUIAutomation, pid: i32) -> Vec<IUIAutomationElement> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let Ok(root) = automation.GetRootElement() else { return vec![] };
        let Some(own) = condition(automation, UIA_ProcessIdPropertyId, pid) else { return vec![] };
        let Some(menu) = condition(automation, UIA_ControlTypePropertyId, UIA_MenuControlTypeId.0) else { return vec![] };
        let Ok(tops) = root.FindAll(TreeScope_Children, &own) else { return vec![] };
        let mut menus = Vec::new();
        for index in 0..tops.Length().unwrap_or(0) {
            let Ok(top) = tops.GetElement(index) else { continue };
            let Ok(found) = top.FindAll(TreeScope_Subtree, &menu) else { continue };
            menus.extend((0..found.Length().unwrap_or(0)).filter_map(|index| found.GetElement(index).ok()));
        }
        menus
    }
}

/// The menu holding the focus, when it moved into one: an opened menu focuses its first item.
fn focused_menu(automation: &IUIAutomation, item: &IUIAutomationElement) -> Option<IUIAutomationElement> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        let focused = automation.GetFocusedElement().ok()?;
        if control_type(&focused) != UIA_MenuItemControlTypeId || automation.CompareElements(&focused, item).ok()?.as_bool() {
            return None;
        }
        automation.ControlViewWalker().ok()?.GetParentElement(&focused).ok()
    }
}

fn is_among(automation: &IUIAutomation, element: &IUIAutomationElement, known: &[IUIAutomationElement]) -> bool {
    // SAFETY: COM calls on this thread's apartment.
    known.iter().any(|other| unsafe { automation.CompareElements(element, other) }.is_ok_and(|same| same.as_bool()))
}

/// Opens the menu `item` opens and returns its items, or `None` when none shows in time. A menu shows its items as its
/// item's children (WPF), or in a popup of its own (WinUI, Windows 11's Notepad), which is told from those opened
/// before, kept in `opened`.
fn open(
    automation: &IUIAutomation,
    item: &IUIAutomationElement,
    pid: i32,
    opened: &mut Vec<IUIAutomationElement>,
) -> Option<Vec<IUIAutomationElement>> {
    let pattern = expand_collapse(item)?;
    // SAFETY: a COM call on this thread's apartment.
    unsafe { pattern.Expand() }.ok()?;
    let deadline = Instant::now() + MENU_OPENS;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let inside = menu_items(automation, item);
        if !inside.is_empty() {
            return Some(inside);
        }
        // The focus finds an opened menu at once; a search of the app's windows finds one that didn't take it.
        let focused = focused_menu(automation, item).filter(|menu| !is_among(automation, menu, opened));
        let candidates: Vec<IUIAutomationElement> = match focused {
            Some(menu) => vec![menu],
            None => open_menus(automation, pid),
        };
        for menu in candidates {
            if is_among(automation, &menu, opened) {
                continue;
            }
            let items = menu_items(automation, &menu);
            if !items.is_empty() {
                opened.push(menu);
                return Some(items);
            }
        }
        if Instant::now() >= deadline {
            // SAFETY: COM calls on this thread's apartment, for the log.
            let focused = unsafe { automation.GetFocusedElement() }.ok();
            log::debug!(
                "{:?} opened no menu in time: {} menus of process {pid} open, focus on {:?} ({})",
                name(item),
                open_menus(automation, pid).len(),
                focused.as_ref().map(name),
                focused.as_ref().map_or(0, |element| control_type(element).0)
            );
            return None;
        }
    }
}

fn close(item: &IUIAutomationElement) {
    if let Some(pattern) = expand_collapse(item) {
        // SAFETY: COM calls on this thread's apartment.
        unsafe {
            if pattern.CurrentExpandCollapseState().is_ok_and(|state| state != ExpandCollapseState_Collapsed) {
                let _ = pattern.Collapse();
            }
        }
    }
}

fn drawn_items(
    automation: &IUIAutomation,
    elements: &[IUIAutomationElement],
    pid: i32,
    depth: usize,
    opened: &mut Vec<IUIAutomationElement>,
) -> Vec<MenuItem> {
    elements
        .iter()
        .map(|element| {
            if control_type(element) == UIA_SeparatorControlTypeId {
                return MenuItem { title: String::new(), is_enabled: false, mark: None, shortcut: None, submenu: None, icon: None };
            }
            // SAFETY: COM calls on this thread's apartment.
            let (is_enabled, accelerator) = unsafe {
                (
                    element.CurrentIsEnabled().is_ok_and(|enabled| enabled.as_bool()),
                    element.CurrentAcceleratorKey().map(|key| key.to_string()).unwrap_or_default(),
                )
            };
            let submenu = has_submenu(element).then(|| {
                if depth >= MAX_OPENED_DEPTH || !is_enabled {
                    return vec![];
                }
                let items = open(automation, element, pid, opened)
                    .map(|items| drawn_items(automation, &items, pid, depth + 1, opened))
                    .unwrap_or_default();
                close(element);
                items
            });
            MenuItem { title: name(element), is_enabled, mark: mark(element), shortcut: mac_shortcut(&accelerator), submenu, icon: None }
        })
        .collect()
}

fn mark(element: &IUIAutomationElement) -> Option<String> {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        if let Ok(toggle) = element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            if toggle.CurrentToggleState().is_ok_and(|state| state == ToggleState_On) {
                return Some("✓".into());
            }
        }
        if let Ok(selection) = element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
            if selection.CurrentIsSelected().is_ok_and(|selected| selected.as_bool()) {
                return Some("•".into());
            }
        }
    }
    None
}

/// Chooses a drawn menu's item as a click does.
fn choose(item: &IUIAutomationElement) -> bool {
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        if let Ok(invoke) = item.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            return invoke.Invoke().is_ok();
        }
        if let Ok(toggle) = item.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            return toggle.Toggle().is_ok();
        }
        if let Ok(selection) = item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
            return selection.Select().is_ok();
        }
    }
    false
}

/// A Windows shortcut as a Mac writes it, with the phone's keys: "Ctrl+Shift+S" is "⇧⌘S", "Alt+F4" is "⌥F4".
pub fn mac_shortcut(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // "Ctrl++" ends in a plus sign of its own.
    let (modifiers, key) = match text.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None => match text.rsplit_once('+') {
            Some((modifiers, key)) => (modifiers, key),
            None => ("", text),
        },
    };
    let (mut command, mut shift, mut option) = (false, false, false);
    for modifier in modifiers.split('+').map(|part| part.trim().to_lowercase()) {
        match modifier.as_str() {
            "ctrl" | "control" | "strg" => command = true,
            "shift" | "umschalt" => shift = true,
            "alt" => option = true,
            _ => {}
        }
    }
    let key = match key.trim().to_lowercase().as_str() {
        "del" | "delete" | "entf" => "⌦".to_owned(),
        "backspace" | "bksp" => "⌫".to_owned(),
        "esc" | "escape" => "⎋".to_owned(),
        "enter" | "return" => "↩".to_owned(),
        "tab" => "⇥".to_owned(),
        "space" => "␣".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "pgup" | "page up" | "pageup" => "⇞".to_owned(),
        "pgdn" | "page down" | "pagedown" => "⇟".to_owned(),
        "home" => "↖".to_owned(),
        "end" => "↘".to_owned(),
        _ => key.trim().to_uppercase(),
    };
    if key.is_empty() {
        return None;
    }
    Some(format!(
        "{}{}{}{key}",
        if option { "⌥" } else { "" },
        if shift { "⇧" } else { "" },
        if command { "⌘" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_read_as_on_a_mac() {
        assert_eq!(mac_shortcut("Ctrl+S").as_deref(), Some("⌘S"));
        assert_eq!(mac_shortcut("Ctrl+Shift+S").as_deref(), Some("⇧⌘S"));
        assert_eq!(mac_shortcut("Alt+F4").as_deref(), Some("⌥F4"));
        assert_eq!(mac_shortcut("F5").as_deref(), Some("F5"));
        assert_eq!(mac_shortcut("Del").as_deref(), Some("⌦"));
        assert_eq!(mac_shortcut("Ctrl++").as_deref(), Some("⌘+"));
        assert_eq!(mac_shortcut("Ctrl+Plus").as_deref(), Some("⌘PLUS"));
        assert_eq!(mac_shortcut(""), None);
    }

    #[test]
    fn titles_lose_their_access_keys() {
        assert_eq!(split_text("&Save\tCtrl+S"), ("Save".to_owned(), Some("⌘S".to_owned())));
        assert_eq!(split_text("Save &As..."), ("Save As...".to_owned(), None));
        assert_eq!(split_text("Fish && Chips"), ("Fish & Chips".to_owned(), None));
    }
}
