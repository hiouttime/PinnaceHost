//! Unlocking the host from this device: its lock screen, its authentication prompts, and the password kept for both.

use crate::codec::{AuthPrompt, HostUser, UnlockFailure};

/// Where typing a password into the host's lock screen stands.
#[derive(Debug, Clone, PartialEq, Eq, Default, uniffi::Enum)]
pub enum UnlockStep {
    #[default]
    Ready,
    /// The host is checking the password and typing it.
    Unlocking,
    Failed { failure: UnlockFailure },
}

/// Where answering the authentication prompt stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum PromptStep {
    #[default]
    Ready,
    /// The host is checking the password and typing it, or approving the prompt.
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
    /// The lock screen was given the empty password since it locked.
    opened: bool,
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

    /// The empty password, for the lock screen of a user who has none: given once, with nobody asked. Where the host
    /// doesn't take it, the person types theirs.
    pub fn open(&mut self) -> Option<String> {
        let passwordless = self.state.user.as_ref().is_some_and(|user| user.passwordless);
        if !passwordless || std::mem::replace(&mut self.opened, true) {
            return None;
        }
        self.state.step = UnlockStep::Unlocking;
        Some(String::new())
    }

    /// The password to answer the prompt with, as `unlock`. `None` for a prompt that only asks for a yes, so that it is
    /// never given one.
    pub fn answer(&mut self, typed: Option<String>) -> Option<String> {
        self.asked()?.method?;
        let kept = typed.is_none();
        let password = typed.or_else(|| self.password.clone())?;
        self.answers_kept = kept;
        self.state.prompt_step = PromptStep::Answering;
        Some(password)
    }

    /// Whether the prompt is one to say yes to, which it then takes as said.
    pub fn approve(&mut self) -> bool {
        let approves = self.asked().is_some_and(|prompt| prompt.method.is_none());
        if approves {
            self.state.prompt_step = PromptStep::Answering;
        }
        approves
    }

    /// The prompt while it waits for an answer.
    fn asked(&self) -> Option<&AuthPrompt> {
        self.state.prompt.as_ref().filter(|_| self.state.prompt_step != PromptStep::Answering)
    }

    /// The host's screen locked, or unlocked without a `user`. Returns the typed password that unlocked it, to keep.
    pub fn screen_lock(&mut self, user: Option<HostUser>) -> Option<String> {
        // Counted from the start each time it locks: clearing it as it unlocks would look like one more wrong password to
        // a card on its way out.
        if self.state.user.is_none() {
            self.state.rejections = 0;
        }
        let unlocked = user.is_none();
        // Told again of the lock screen the empty password went to, as right after a session starts, nothing is new.
        self.opened &= self.state.user == user;
        if !self.opened {
            self.state.step = UnlockStep::Ready;
        }
        self.state.user = user;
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
            self.state.prompt_step = match failure {
                UnlockFailure::WrongPassword => PromptStep::WrongPassword,
                UnlockFailure::TooManyAttempts => PromptStep::TooManyAttempts,
            };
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
    use crate::codec::UnlockMethod;

    fn user(passwordless: bool) -> HostUser {
        let method = UnlockMethod::Password;
        HostUser { name: "Ann".into(), picture: None, computer_name: "Studio".into(), method, passwordless }
    }

    fn locked(password: Option<&str>) -> Unlock {
        let mut unlock = Unlock::default();
        unlock.set_password(password.map(String::from));
        assert_eq!(unlock.screen_lock(Some(user(false))), None);
        unlock
    }

    #[test]
    fn the_lock_screen_of_a_user_without_a_password_is_opened_once() {
        let mut unlock = Unlock::default();
        unlock.screen_lock(Some(user(true)));
        assert_eq!(unlock.open().as_deref(), Some(""));
        unlock.screen_lock(Some(user(true)));
        assert_eq!(unlock.state.step, UnlockStep::Unlocking, "told again as the session starts, it is still opening");
        assert_eq!(unlock.open(), None);
        assert_eq!(unlock.screen_lock(None), None, "nothing to keep");
        unlock.screen_lock(Some(user(true)));
        assert_eq!(unlock.open().as_deref(), Some(""), "it locked again");
        unlock.fail(UnlockFailure::WrongPassword);
        assert_eq!(unlock.open(), None, "the person types theirs");
        assert_eq!(locked(None).open(), None, "a user with a password is asked for it");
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
        unlock.show_prompt(Some(AuthPrompt { text: "Install?".into(), method: Some(UnlockMethod::Password) }));
        assert!(!unlock.approve(), "a yes is not what it asks for");
        assert_eq!(unlock.answer(Some("typo".into())).as_deref(), Some("typo"));
        unlock.fail(UnlockFailure::WrongPassword);
        assert_eq!(unlock.state.prompt_step, PromptStep::WrongPassword);
        assert_eq!(unlock.answer(None).as_deref(), Some("old"));
        unlock.show_prompt(None);
        assert_eq!((unlock.state.prompt.as_ref(), unlock.state.prompt_step), (None, PromptStep::Ready));
        assert_eq!((unlock.state.rejections, &unlock.state.step), (0, &UnlockStep::Ready));
    }

    #[test]
    fn a_prompt_that_asks_for_a_yes_is_given_no_password() {
        let mut unlock = locked(Some("kept"));
        assert!(!unlock.approve(), "nothing to approve");
        unlock.show_prompt(Some(AuthPrompt { text: "Allow?".into(), method: None }));
        assert_eq!((unlock.answer(None), unlock.answer(Some("typed".into()))), (None, None));
        assert!(unlock.approve());
        assert!(!unlock.approve(), "once");
        unlock.show_prompt(None);
        assert_eq!(unlock.state.prompt_step, PromptStep::Ready);
    }
}
