//! Start's apps, and the icons the shell draws for them and for everything else that opens. Windows lists the apps to
//! the person signed in alone: `SYSTEM` finds none, not even in that person's name. So the system service's host starts
//! this program again as them (`serve`) and asks that run, through pipes; a test's host, run by that person from a
//! console, asks the shell itself.

use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write, pipe};
use std::sync::{Mutex, PoisonError};

use pinnace_protocol::codec::LauncherApp;
use windows::Win32::System::Threading::PROCESS_CREATION_FLAGS;

use crate::hardware::Com;
use crate::launcher::StartApp;
use crate::{launcher, system};

/// The argument that makes a run of this program the one that is asked (`serve`).
pub const APPS: &str = "--apps";

/// The apps as last listed.
static LISTED: Mutex<Vec<StartApp>> = Mutex::new(Vec::new());

/// The apps as last listed, for the launcher after a window closed, which needs no new list.
pub fn listed() -> Vec<LauncherApp> {
    LISTED.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(app, _)| app.clone()).collect()
}

/// The app `path` opens, when it was among those last listed.
pub fn find(path: &str) -> Option<StartApp> {
    LISTED.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(app, _)| app.path == path).cloned()
}

/// Who draws the icons: the run of this program as the person signed in, by its pipes, or this process itself.
pub struct Icons(Option<(PipeWriter, BufReader<PipeReader>)>);

/// Every app in Start, sorted by name, and who draws their icons. Call on a thread with COM.
pub fn list() -> (Vec<LauncherApp>, Icons) {
    let answer = match system::is_agent() {
        true => ask_person(),
        false => launcher::apps().map(|apps| (apps, Icons(None))).map_err(Into::into),
    };
    let (apps, icons) = answer.unwrap_or_else(|error| {
        log::warn!("Start's apps can't be listed: {error}");
        (vec![], Icons(None))
    });
    *LISTED.lock().unwrap_or_else(PoisonError::into_inner) = apps;
    (listed(), icons)
}

/// Starts this program as the person signed in and takes its list.
fn ask_person() -> anyhow::Result<(Vec<StartApp>, Icons)> {
    let (their_paths, paths) = pipe()?;
    let (answers, their_answers) = pipe()?;
    let program = std::env::current_exe()?;
    let command = format!("\"{}\" {APPS}", program.display());
    let pipes = Some((&their_paths, &their_answers));
    system::start_as(*system::console_user()?, &program, &command, PROCESS_CREATION_FLAGS(0), pipes)?;
    // Theirs alone from here on, so that reading ends when that run does.
    drop((their_paths, their_answers));
    let mut answers = BufReader::new(answers);
    let mut list = String::new();
    answers.read_line(&mut list)?;
    let apps = serde_json::from_str::<Result<_, String>>(&list)?.map_err(anyhow::Error::msg)?;
    Ok((apps, Icons(Some((paths, answers)))))
}

impl Icons {
    /// The icon of whatever `path` opens, as PNG.
    pub fn icon(&mut self, path: &str) -> Option<Vec<u8>> {
        let Some((paths, answers)) = &mut self.0 else { return launcher::icon_png(path) };
        writeln!(paths, "{path}").ok()?;
        let mut length = [0; 4];
        answers.read_exact(&mut length).ok()?;
        let mut png = Vec::new();
        answers.take(u32::from_le_bytes(length).into()).read_to_end(&mut png).ok()?;
        (!png.is_empty()).then_some(png)
    }
}

/// Answers the system service's host as the person signed in: the apps as a line of JSON, then for each line it sends,
/// a path, the icon as PNG after its length, 0 for none. Ends when that host closes its pipe.
pub fn serve() -> anyhow::Result<()> {
    let _com = Com::single_threaded();
    let mut answers = std::io::stdout().lock();
    serde_json::to_writer(&mut answers, &launcher::apps().map_err(|error| error.message()))?;
    writeln!(answers)?;
    for path in std::io::stdin().lock().lines() {
        let png = launcher::icon_png(&path?).unwrap_or_default();
        answers.write_all(&(png.len() as u32).to_le_bytes())?;
        answers.write_all(&png)?;
        answers.flush()?;
    }
    Ok(())
}
