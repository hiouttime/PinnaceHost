//! Unlocking the host from this device: its lock screen, its authentication prompts, and the password kept for both.

use crate::codec::{HostUser, UnlockFailure};

/// Where typing a password into the host's lock screen stands.
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Enum)]
pub enum UnlockStep {
    #[default]
    Ready,
    /// The host is checking the password and typing it.
    Unlocking,
    Failed { failure: UnlockFailure },
}

/// The host's authentication prompt: what it asks, and whether a pattern answers it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AuthPrompt {
    pub text: String,
    pub pattern: bool,
}

/// Where answering the authentication prompt stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum PromptStep {
    #[default]
    Ready,
    /// The host is checking the password and typing it.
    Answering,
    /// The host turned the password down.
    WrongPassword,
    /// The host turned down too many from this device, and won't check another for a while.
    TooManyAttempts,
}

/// What there is to unlock.
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Record)]
pub struct UnlockState {
    /// Whose password unlocks the host, while its screen is locked.
    pub user: Option<HostUser>,
    pub step: UnlockStep,
    /// How many passwords the host turned down since it locked.
    pub rejections: u32,
    pub prompt: Option<AuthPrompt>,
    pub prompt_step: PromptStep,
    /// A password is kept for the host, saved once the host took it.
    pub has_password: bool,
}

#[derive(Default)]
pub struct Unlock {
    pub state: UnlockState,
    password: Option<String>,
    /// The password on its way was typed, and is the one to keep once it unlocked the host.
    typed: Option<String>,
    /// The prompt is being answered with the kept password.
    answers_kept: bool,
}

impl Unlock {
    pub fn set_password(&mut self, password: Option<String>) {
        self.state.has_password = password.is_some();
        self.password = password;
    }

    /// The session ended, and with it what the host last said.
    pub fn reset(&mut self) {
        let password = self.password.take();
        *self = Unlock::default();
        self.set_password(password);
    }

    /// The saved password didn't let this device in, and is the one to forget: every connection would give it again, and
    /// each time it would count toward locking the host's password checks.
    pub fn turned_down(&mut self) -> Option<String> {
        self.state.has_password = false;
        self.password.take()
    }

    /// The password to unlock the screen with: the one typed, or the kept one. `None` while there is nothing to unlock.
    pub fn unlock(&mut self, typed: Option<String>) -> Option<String> {
        if self.state.user.is_none() || self.state.step == UnlockStep::Unlocking {
            return None;
        }
        let password = typed.clone().or_else(|| self.password.clone())?;
        self.typed = typed;
        self.state.step = UnlockStep::Unlocking;
        Some(password)
    }

    /// The password to answer the prompt with, as `unlock`.
    pub fn answer(&mut self, typed: Option<String>) -> Option<String> {
        if self.state.prompt.is_none() || self.state.prompt_step == PromptStep::Answering {
            return None;
        }
        let kept = typed.is_none();
        let password = typed.or_else(|| self.password.clone())?;
        self.answers_kept = kept;
        self.state.prompt_step = PromptStep::Answering;
        Some(password)
    }

    /// The host's screen locked, or unlocked without a `user`. Returns the typed password that unlocked it, to keep.
    pub fn screen_lock(&mut self, user: Option<HostUser>) -> Option<String> {
        // Counted from the start each time it locks: clearing it as it unlocks would look like one more wrong password to
        // a card on its way out.
        if self.state.user.is_none() {
            self.state.rejections = 0;
        }
        let unlocked = user.is_none();
        self.state.user = user;
        self.state.step = UnlockStep::Ready;
        self.typed.take_if(|_| unlocked)
    }

    pub fn show_prompt(&mut self, prompt: Option<AuthPrompt>) {
        if prompt.is_none() {
            self.state.prompt_step = PromptStep::Ready;
        }
        self.state.prompt = prompt;
    }

    /// The host didn't type the password it was given last, for its prompt while one is being answered, else for its
    /// lock screen. A kept one it called wrong isn't given again over this connection, but stays saved: to the host, a
    /// lock screen that was slow to take the right one looks the same. Where it did change, the one typed next replaces it.
    pub fn fail(&mut self, failure: UnlockFailure) {
        let wrong = failure == UnlockFailure::WrongPassword;
        if self.state.prompt_step == PromptStep::Answering {
            match failure {
                UnlockFailure::WrongPassword => self.state.prompt_step = PromptStep::WrongPassword,
                UnlockFailure::TooManyAttempts => self.state.prompt_step = PromptStep::TooManyAttempts,
                UnlockFailure::PromptGone => self.show_prompt(None),
            }
            if wrong && self.answers_kept {
                self.set_password(None);
            }
            return;
        }
        self.state.step = UnlockStep::Failed { failure };
        self.state.rejections += u32::from(wrong);
        if self.typed.take().is_none() && wrong {
            self.set_password(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked(password: Option<&str>) -> Unlock {
        let mut unlock = Unlock::default();
        unlock.set_password(password.map(String::from));
        let user = HostUser { name: "Ann".into(), picture: None, computer_name: "Studio".into(), pattern: false };
        assert_eq!(unlock.screen_lock(Some(user)), None);
        unlock
    }

    #[test]
    fn a_typed_password_is_kept_once_it_unlocked_the_host() {
        let mut unlock = locked(None);
        assert_eq!(unlock.unlock(None), None);
        assert_eq!(unlock.unlock(Some("typo".into())).as_deref(), Some("typo"));
        assert_eq!(unlock.unlock(Some("again".into())), None, "one at a time");
        unlock.fail(UnlockFailure::WrongPassword);
        assert_eq!(unlock.state.rejections, 1);
        unlock.unlock(Some("right".into()));
        assert_eq!(unlock.screen_lock(None), Some("right".into()));
        assert_eq!((unlock.state.rejections, unlock.unlock(Some("late".into()))), (1, None));
    }

    #[test]
    fn a_kept_password_the_lock_screen_did_not_take_is_not_given_again() {
        let mut unlock = locked(Some("old"));
        assert_eq!(unlock.unlock(None).as_deref(), Some("old"));
        unlock.fail(UnlockFailure::WrongPassword);
        assert!(!unlock.state.has_password);
        assert_eq!(unlock.unlock(None), None);
        assert_eq!(unlock.turned_down(), None, "nothing to forget");
    }

    #[test]
    fn a_prompt_takes_the_failure_while_it_is_answered() {
        let mut unlock = locked(Some("old"));
        unlock.show_prompt(Some(AuthPrompt { text: "Install?".into(), pattern: false }));
        assert_eq!(unlock.answer(Some("typo".into())).as_deref(), Some("typo"));
        unlock.fail(UnlockFailure::WrongPassword);
        assert_eq!(unlock.state.prompt_step, PromptStep::WrongPassword);
        assert_eq!(unlock.answer(None).as_deref(), Some("old"));
        unlock.fail(UnlockFailure::PromptGone);
        assert_eq!((unlock.state.prompt.as_ref(), unlock.state.prompt_step), (None, PromptStep::Ready));
        assert_eq!((unlock.state.rejections, &unlock.state.step), (0, &UnlockStep::Ready));
    }
}
