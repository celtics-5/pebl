//! Full Drive's rules: when to ask for permission, when to fall back, what to save. No Windows calls, so every path
//! (a declined prompt, a failed launch, a helper that dies) is tested with made-up codes.

/// ShellExecuteEx when the user declines the prompt (winerror.h).
pub const ERROR_CANCELLED: u32 = 1223;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    /// User folders and apps.
    #[default]
    Scoped,
    /// Full Drive is saved as the choice, but nobody has been asked since the app started.
    NeedsPermission,
    /// The prompt is up, or the helper is indexing; user folders are still searched.
    Starting,
    /// The helper answers.
    Drive,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Notice {
    Declined,
    Failed(u32),
    Stopped,
}

impl Notice {
    pub fn text(self) -> String {
        match self {
            Notice::Declined => "Full Drive was not allowed. Searching your files and apps.".into(),
            Notice::Failed(code) => format!("Full Drive could not start (error {code}). Searching your files and apps."),
            Notice::Stopped => "Full Drive stopped. Searching your files and apps.".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// The app started with this choice saved.
    Startup { drive: bool },
    /// The user chose Full Drive.
    Enable,
    /// The user chose user folders.
    Disable,
    LaunchFailed(u32),
    Ready,
    /// The helper reported it cannot work.
    Failed(u32),
    /// The connection ended.
    Gone,
}

/// What the app must do after an input.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// Save this choice (true: Full Drive).
    pub save: Option<bool>,
    pub launch: bool,
    pub stop_helper: bool,
    /// Switch the app's own engine: `true` to the drives the helper leaves to it, `false` back to user folders.
    pub local: Option<bool>,
}

#[derive(Default)]
pub struct Machine {
    pub mode: Mode,
    pub notice: Option<Notice>,
}

impl Machine {
    pub fn on(&mut self, input: Input) -> Step {
        let mut step = Step::default();
        let helper = matches!(self.mode, Mode::Starting | Mode::Drive);
        match input {
            // Never a prompt at start.
            Input::Startup { drive } => self.mode = if drive { Mode::NeedsPermission } else { Mode::Scoped },
            Input::Enable if !helper => {
                self.mode = Mode::Starting;
                self.notice = None;
                step.save = Some(true);
                step.launch = true;
            }
            Input::Disable if self.mode != Mode::Scoped => {
                self.fall_back(&mut step);
                self.notice = None;
            }
            Input::Ready if self.mode == Mode::Starting => {
                self.mode = Mode::Drive;
                step.local = Some(true);
            }
            Input::LaunchFailed(code) if self.mode == Mode::Starting => {
                self.fall_back(&mut step);
                self.notice = Some(if code == ERROR_CANCELLED { Notice::Declined } else { Notice::Failed(code) });
            }
            Input::Failed(code) if helper => {
                self.fall_back(&mut step);
                self.notice = Some(Notice::Failed(code));
            }
            Input::Gone if helper => {
                self.fall_back(&mut step);
                self.notice = Some(Notice::Stopped);
            }
            // Repeats, and late news from a helper already given up on.
            _ => {}
        }
        step
    }

    fn fall_back(&mut self, step: &mut Step) {
        step.stop_helper = matches!(self.mode, Mode::Starting | Mode::Drive);
        // The app's own engine only moved away from user folders once the helper was ready.
        step.local = (self.mode == Mode::Drive).then_some(false);
        step.save = Some(false);
        self.mode = Mode::Scoped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starting() -> Machine {
        let mut m = Machine::default();
        assert_eq!(m.on(Input::Enable), Step { save: Some(true), launch: true, ..Step::default() });
        assert_eq!(m.mode, Mode::Starting);
        m
    }

    #[test]
    fn startup_never_prompts() {
        let mut m = Machine::default();
        assert_eq!(m.on(Input::Startup { drive: true }), Step::default());
        assert_eq!(m.mode, Mode::NeedsPermission);
        assert!(m.on(Input::Enable).launch);
        assert_eq!(Machine::default().on(Input::Startup { drive: false }), Step::default());
    }

    #[test]
    fn a_declined_or_failed_prompt_returns_to_user_files() {
        for (code, notice) in [(ERROR_CANCELLED, Notice::Declined), (5, Notice::Failed(5))] {
            let mut m = starting();
            let step = m.on(Input::LaunchFailed(code));
            assert_eq!((m.mode, m.notice), (Mode::Scoped, Some(notice)));
            assert_eq!((step.save, step.local, step.launch), (Some(false), None, false));
        }
    }

    #[test]
    fn a_helper_that_dies_falls_back() {
        // While indexing: user files never stopped being searched.
        let mut m = starting();
        let step = m.on(Input::Gone);
        assert_eq!((m.mode, m.notice, step.local, step.save), (Mode::Scoped, Some(Notice::Stopped), None, Some(false)));
        // Mid-session: the app's engine goes back to user files.
        let mut m = starting();
        assert_eq!(m.on(Input::Ready).local, Some(true));
        let step = m.on(Input::Gone);
        assert_eq!((m.mode, step.local, step.save, step.stop_helper), (Mode::Scoped, Some(false), Some(false), true));
        let mut m = starting();
        m.on(Input::Failed(5));
        assert_eq!((m.mode, m.notice), (Mode::Scoped, Some(Notice::Failed(5))));
    }

    #[test]
    fn turning_it_off_and_late_news() {
        let mut m = starting();
        m.on(Input::Ready);
        assert!(!m.on(Input::Enable).launch, "already on");
        let step = m.on(Input::Disable);
        assert_eq!((m.mode, m.notice, step.stop_helper, step.local), (Mode::Scoped, None, true, Some(false)));
        for late in [Input::Gone, Input::Ready, Input::LaunchFailed(5), Input::Failed(5), Input::Disable] {
            assert_eq!(m.on(late), Step::default(), "{late:?}");
            assert_eq!(m.notice, None);
        }
        let mut waiting = Machine::default();
        waiting.on(Input::Startup { drive: true });
        assert_eq!(waiting.on(Input::Disable), Step { save: Some(false), ..Step::default() });
    }
}
