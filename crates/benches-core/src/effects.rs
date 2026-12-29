use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::Sender;
use libghostty_vt::Terminal;
use libghostty_vt::color::Rgb;
use libghostty_vt::effect::{
    self, ClipboardMime, ClipboardRead, ClipboardReadError, ClipboardReplyContent, ClipboardWrite,
    ClipboardWriteError, ConformanceLevel, DesktopNotification, DeviceAttributeFeature,
    DeviceAttributes, DeviceType, PrimaryDeviceAttributes, ProgramStatus, ProgramStatusKind,
    ProgramStatusState, ProgressReport, ProgressState, Replied, SecondaryDeviceAttributes,
    SemanticPrompt, SemanticPromptKind, TertiaryDeviceAttributes, UnknownSequence,
};
use libghostty_vt::report::{ColorScheme, SizeReportSize};

use crate::LogErr;
use crate::clipboard::{ClipboardLocation, ClipboardRequest, Wanted};
use crate::config::{ClipboardAccess, TerminalSettings, Theme};
use crate::glyph_protocol::{self, Glyphs};
use crate::protocol::{Event, ProgramState, Progress, ProgressKind};
use crate::terminal_input::paste_text;

pub(crate) struct Finished {
    pub failed: bool,
    /// Ran past the configured threshold.
    pub long: bool,
}

/// Times commands from OSC 133 C to D. A shell and its integration may both emit the marks, so
/// only the first C and the first D after it count.
#[derive(Default)]
struct CommandTimer {
    started: Option<Instant>,
}

impl CommandTimer {
    fn start(&mut self, now: Instant) {
        self.started.get_or_insert(now);
    }

    fn finish(
        &mut self,
        now: Instant,
        exit_code: Option<i32>,
        threshold: Option<Duration>,
    ) -> Option<Finished> {
        let ran = now.saturating_duration_since(self.started.take()?);
        Some(Finished {
            failed: exit_code.is_some_and(|code| code != 0),
            long: threshold.is_some_and(|threshold| ran >= threshold),
        })
    }
}

/// What the program asked of Benches during a write, for the actor to act on once it returns.
#[derive(Default)]
pub(crate) struct Reported {
    pub title_changed: bool,
    pub pwd_changed: bool,
    pub alerted: bool,
    /// A desktop notification's title and body.
    pub notice: Option<(String, String)>,
    /// The latest progress report, where `Some(None)` ends one.
    pub progress: Option<Option<Progress>>,
    pub finished: Vec<Finished>,
    pub clipboard: Vec<Event>,
    /// The shell drew the prompt that `redrawing_prompt` waits for, and no command ran since.
    pub prompt_redrawn: bool,
}

/// Called when a program starts or ends a synchronized update (mode 2026).
pub(crate) type RenderHold = Box<dyn FnMut(&Terminal<'_>, bool)>;

/// Whether `theme` is light or dark, as programs are told.
pub(crate) fn color_scheme(theme: &Theme) -> ColorScheme {
    let Rgb { r, g, b } = theme.background;
    let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
    if luma < 128.0 {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    }
}

/// The terminal's one effect handler: its replies to the program, and what the program reports.
pub(crate) struct SessionEffects {
    pty: Sender<Vec<u8>>,
    /// What the clipboard read being held asks for, and whether it needs the user's permission.
    /// Its busy reply is kept from the program, as `Msg::ClipboardReply` sends the real one.
    holding_read: Option<(Wanted, bool)>,
    scheme: ColorScheme,
    features: Vec<DeviceAttributeFeature>,
    clipboard_read: ClipboardAccess,
    clipboard_write: ClipboardAccess,
    command_finish_after: Option<Duration>,
    commands: CommandTimer,
    /// What the user last pasted, for a program in paste event mode (5522) to read.
    pasted: String,
    pub render_hold: Option<RenderHold>,
    pub reported: Reported,
    pub glyphs: Glyphs,
    /// The state of OSC 7501's root record, which is the program as a whole.
    pub program_state: Option<ProgramState>,
    /// The shell was asked to draw its prompt again and hasn't yet.
    pub redrawing_prompt: bool,
}

impl SessionEffects {
    pub fn new(pty: Sender<Vec<u8>>, settings: &TerminalSettings) -> Self {
        let mut effects = Self {
            pty,
            holding_read: None,
            scheme: ColorScheme::Dark,
            features: Vec::new(),
            clipboard_read: ClipboardAccess::Deny,
            clipboard_write: ClipboardAccess::Deny,
            command_finish_after: None,
            commands: CommandTimer::default(),
            pasted: String::new(),
            render_hold: None,
            reported: Reported::default(),
            glyphs: Glyphs::default(),
            program_state: None,
            redrawing_prompt: false,
        };
        effects.configure(settings);
        effects
    }

    /// The query replies match Ghostty's, so programs that probe it for features behave the same here.
    pub fn configure(&mut self, settings: &TerminalSettings) {
        self.scheme = color_scheme(&settings.theme);
        self.features = vec![DeviceAttributeFeature::ANSI_COLOR];
        if settings.clipboard_write != ClipboardAccess::Deny {
            self.features.push(DeviceAttributeFeature::CLIPBOARD);
        }
        self.clipboard_read = settings.clipboard_read;
        self.clipboard_write = settings.clipboard_write;
        self.command_finish_after = settings.command_finish_after;
    }

    /// Drops the state of a program that has exited, unless it says how its work ended.
    pub fn end_program(&mut self) {
        self.program_state = self
            .program_state
            .filter(|state| matches!(state, ProgramState::Done | ProgramState::Error));
    }

    /// Enquiry (ENQ) is left unregistered, so it goes unanswered, as in Ghostty.
    pub fn install(self, terminal: &mut Terminal<'_>) -> Result<()> {
        terminal.set_unknown_max_bytes(Some(glyph_protocol::MAX_MESSAGE))?;
        terminal
            .register_effects(self)?
            .with_on_pty_write()?
            .with_on_render_hold()?
            .with_on_title_changed()?
            .with_on_pwd_changed()?
            .with_on_bell()?
            .with_on_desktop_notification()?
            .with_on_program_status()?
            .with_on_progress_report()?
            .with_on_semantic_prompt()?
            .with_on_clipboard_write()?
            .with_on_clipboard_read()?
            .with_on_device_attributes()?
            .with_on_xtversion()?
            .with_on_color_scheme()?
            .with_on_size()?
            .with_on_reset()?
            .with_on_unknown_sequence()?;
        Ok(())
    }

    pub fn of<'t>(terminal: &'t mut Terminal<'_>) -> Result<&'t mut Self> {
        Ok(terminal.effect_handler_mut::<Self>()?)
    }

    /// A program in paste event mode is sent an event instead of the text, then reads the text.
    pub fn paste(terminal: &mut Terminal<'_>, text: &str, allow_unsafe: bool) -> Result<bool> {
        Self::of(terminal)?.pasted = text.to_owned();
        paste_text(terminal, text, allow_unsafe)
    }
}

impl effect::OnPtyWrite for SessionEffects {
    fn on_pty_write<'t>(&mut self, _: &'t Terminal<'_>, data: &'t [u8]) {
        // A reply we can't read goes to the program, which would otherwise wait forever.
        if let Some((wanted, ask)) = self.holding_read.take()
            && let Some(read) =
                ClipboardRequest::from_busy_reply(data, wanted).log_err("hold a clipboard read")
        {
            (self.reported.clipboard).push(Event::ClipboardRead { read, ask });
        } else {
            self.pty.send(data.to_vec()).log_err("queue PTY reply");
        }
    }
}

impl effect::OnRenderHold for SessionEffects {
    fn on_render_hold(&mut self, terminal: &Terminal<'_>, held: bool) {
        if let Some(hold) = &mut self.render_hold {
            hold(terminal, held);
        }
    }
}

impl effect::OnTitleChanged for SessionEffects {
    fn on_title_changed(&mut self, _: &Terminal<'_>) {
        self.reported.title_changed = true;
    }
}

impl effect::OnPwdChanged for SessionEffects {
    fn on_pwd_changed(&mut self, _: &Terminal<'_>) {
        self.reported.pwd_changed = true;
    }
}

impl effect::OnBell for SessionEffects {
    fn on_bell(&mut self, _: &Terminal<'_>) {
        self.reported.alerted = true;
    }
}

impl effect::OnDesktopNotification for SessionEffects {
    fn on_desktop_notification<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        notification: DesktopNotification<'t>,
    ) {
        self.reported.alerted = true;
        self.reported.notice = Some((
            String::from_utf8_lossy(notification.title()).into_owned(),
            String::from_utf8_lossy(notification.body()).into_owned(),
        ));
    }
}

impl effect::OnProgramStatus for SessionEffects {
    fn on_program_status<'t>(&mut self, _: &'t Terminal<'_>, report: ProgramStatus<'t>) {
        let Ok(state) = report.state() else { return };
        if report.id().is_empty() {
            self.program_state = match state {
                ProgramStatusState::Idle => Some(ProgramState::Idle),
                ProgramStatusState::Working => Some(ProgramState::Working),
                ProgramStatusState::Blocked => Some(ProgramState::Blocked),
                ProgramStatusState::Done => Some(ProgramState::Done),
                ProgramStatusState::Error => Some(ProgramState::Error),
                ProgramStatusState::Clear => None,
                _ => return,
            };
        }
        if state != ProgramStatusState::Blocked {
            return;
        }
        self.reported.alerted = true;
        let body = match report.kind() {
            Ok(ProgramStatusKind::Permission) => "Needs permission",
            Ok(ProgramStatusKind::Question) => "Has a question",
            Ok(ProgramStatusKind::Auth) => "Needs authentication",
            _ => "Needs input",
        };
        // A program's own OSC 9 or 777 text for the same prompt is more specific.
        self.reported
            .notice
            .get_or_insert_with(|| (String::new(), body.to_owned()));
    }
}

impl effect::OnProgressReport for SessionEffects {
    fn on_progress_report<'t>(&mut self, _: &'t Terminal<'_>, report: ProgressReport<'t>) {
        let Ok(state) = report.state() else { return };
        let percent = report.progress().unwrap_or(0).min(100);
        let kind = match state {
            ProgressState::Remove => None,
            ProgressState::Set => Some(ProgressKind::Normal),
            ProgressState::Error => Some(ProgressKind::Error),
            ProgressState::Indeterminate => Some(ProgressKind::Indeterminate),
            ProgressState::Pause => Some(ProgressKind::Paused),
            _ => return,
        };
        self.reported.progress = Some(kind.map(|kind| Progress { kind, percent }));
    }
}

impl effect::OnSemanticPrompt for SessionEffects {
    fn on_semantic_prompt<'t>(&mut self, _: &'t Terminal<'_>, prompt: SemanticPrompt<'t>) {
        match prompt.kind() {
            Ok(SemanticPromptKind::PromptStart) => {
                self.end_program();
                self.reported.prompt_redrawn |= std::mem::take(&mut self.redrawing_prompt);
            }
            Ok(SemanticPromptKind::OutputStart) => {
                self.redrawing_prompt = false;
                self.reported.prompt_redrawn = false;
                self.commands.start(Instant::now());
                self.program_state = None;
            }
            Ok(SemanticPromptKind::CommandEnd) => {
                if let Some(command) = self.commands.finish(
                    Instant::now(),
                    prompt.exit_code(),
                    self.command_finish_after,
                ) {
                    self.reported.finished.push(command);
                }
            }
            _ => {}
        }
    }
}

impl effect::OnReset for SessionEffects {
    /// A full reset clears the title and directory without their own effects, and ends whatever
    /// command was running.
    fn on_reset(&mut self, _: &Terminal<'_>) {
        self.reported.title_changed = true;
        self.reported.pwd_changed = true;
        self.commands = CommandTimer::default();
        self.program_state = None;
        glyph_protocol::clear(&mut self.glyphs);
    }
}

impl effect::OnUnknownSequence for SessionEffects {
    fn on_unknown_sequence<'t>(&mut self, _: &'t Terminal<'_>, sequence: UnknownSequence<'t>) {
        if let UnknownSequence::Apc { content, .. } = sequence
            && let Some(message) = glyph_protocol::message(content)
            && let Some(reply) =
                glyph_protocol::receive(&mut self.glyphs, &String::from_utf8_lossy(message))
        {
            self.pty.send(reply.into_bytes()).log_err("queue PTY reply");
        }
    }
}

impl effect::OnClipboardWrite for SessionEffects {
    fn on_clipboard_write<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        request: ClipboardWrite<'t>,
    ) -> Replied {
        let mut contents = request.contents().peekable();
        let text = if contents.peek().is_none() {
            Some(String::new())
        } else {
            contents
                .find(|content| content.mime == b"text/plain")
                .map(|content| String::from_utf8_lossy(content.data).into_owned())
        };
        match (self.clipboard_write, text) {
            (ClipboardAccess::Deny, _) => request.reply(Err(ClipboardWriteError::Denied)).finish(),
            (_, None) => request
                .reply(Err(ClipboardWriteError::Unsupported))
                .finish(),
            (access, Some(text)) => {
                self.reported.clipboard.push(Event::ClipboardWrite {
                    text,
                    primary: request.location() != ClipboardLocation::Standard,
                    ask: access == ClipboardAccess::Ask,
                });
                request.reply(Ok(())).finish()
            }
        }
    }
}

impl effect::OnClipboardRead for SessionEffects {
    /// libghostty answers a read only from inside this callback, which must not wait for the UI.
    /// So a permitted read is answered as busy, which `on_pty_write` keeps for
    /// `Msg::ClipboardReply` to answer later.
    fn on_clipboard_read<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        request: ClipboardRead<'t>,
    ) -> Replied {
        // Only a paste event's password grants a read, and the user pasted, so it needs no permission.
        if request.granted() {
            let pasted = self.pasted.clone();
            let contents = [ClipboardReplyContent::new(b"text/plain", pasted.as_bytes())];
            let wanted = request.mimes().any(|mime| mime == b"text/plain");
            return request
                .reply(Ok(if wanted { &contents } else { &[] }))
                .with_available_mimes(&[ClipboardMime::new(b"text/plain")])
                .finish();
        }
        let wanted = Wanted {
            mimes: (request.mimes())
                .map(|mime| String::from_utf8_lossy(mime).into_owned())
                .collect(),
            list: request.list(),
        };
        let error = match self.clipboard_read {
            ClipboardAccess::Deny => ClipboardReadError::Denied,
            _ if wanted == Wanted::default() => return request.reply(Ok(&[])).finish(),
            access => {
                // Kitty lists the types without asking, as that shares none of the contents.
                let ask = access == ClipboardAccess::Ask && !wanted.mimes.is_empty();
                self.holding_read = Some((wanted, ask));
                ClipboardReadError::Busy
            }
        };
        // The reply re-enters `on_pty_write` with this handler, so nothing may touch `self` after it.
        request.reply(Err(error)).finish()
    }
}

impl effect::OnDeviceAttributes for SessionEffects {
    fn on_device_attributes(&mut self, _: &Terminal<'_>) -> Option<DeviceAttributes> {
        Some(DeviceAttributes {
            primary: PrimaryDeviceAttributes::new(ConformanceLevel::LEVEL_2, &self.features),
            secondary: SecondaryDeviceAttributes {
                device_type: DeviceType::VT220,
                firmware_version: 10,
                rom_cartridge: 0,
            },
            tertiary: TertiaryDeviceAttributes::default(),
        })
    }
}

impl effect::OnXtversion for SessionEffects {
    fn on_xtversion<'t>(&mut self, _: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(concat!("benches ", env!("CARGO_PKG_VERSION")).as_bytes())
    }
}

impl effect::OnColorScheme for SessionEffects {
    fn on_color_scheme(&mut self, _: &Terminal<'_>) -> Option<ColorScheme> {
        Some(self.scheme)
    }
}

impl effect::OnSize for SessionEffects {
    fn on_size(&mut self, terminal: &Terminal<'_>) -> Option<SizeReportSize> {
        let (cols, rows) = (terminal.cols().ok()?, terminal.rows().ok()?);
        Some(SizeReportSize {
            rows,
            columns: cols,
            cell_width: terminal.width_px().ok()?.checked_div(u32::from(cols))?,
            cell_height: terminal.height_px().ok()?.checked_div(u32::from(rows))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::glyph_protocol::Claim;
    use crate::grid::new_terminal;

    fn settings(theme: Theme, read: ClipboardAccess, write: ClipboardAccess) -> TerminalSettings {
        TerminalSettings {
            theme,
            clipboard_read: read,
            clipboard_write: write,
            ..Config::default().terminal(true)
        }
    }

    /// A terminal with the session's effects, and what it writes back to the program.
    fn session(
        settings: &TerminalSettings,
    ) -> (Terminal<'static>, crossbeam_channel::Receiver<Vec<u8>>) {
        let mut terminal = new_terminal(80, 24).unwrap();
        let (pty, replies) = crossbeam_channel::unbounded();
        SessionEffects::new(pty, settings)
            .install(&mut terminal)
            .unwrap();
        (terminal, replies)
    }

    fn reply_with(settings: &TerminalSettings, query: &[u8]) -> Vec<u8> {
        let (mut terminal, replies) = session(settings);
        terminal.resize(80, 24, 9, 18).unwrap();
        replies.try_iter().for_each(drop);
        terminal.vt_write(query);
        replies.try_iter().flatten().collect()
    }

    fn reply_to(theme: Theme, query: &[u8]) -> Vec<u8> {
        let allow = ClipboardAccess::Allow;
        reply_with(&settings(theme, allow, allow), query)
    }

    #[test]
    fn device_attributes_quack_as_a_level_two_terminal_with_ghosttys_features() {
        assert_eq!(reply_to(Theme::default(), b"\x1b[c"), b"\x1b[?62;22;52c");
        assert_eq!(reply_to(Theme::default(), b"\x1b[>c"), b"\x1b[>1;10;0c");
        assert_eq!(
            reply_to(Theme::default(), b"\x1b[=c"),
            b"\x1bP!|00000000\x1b\\"
        );
    }

    #[test]
    fn device_attributes_omit_clipboard_when_writes_are_denied() {
        let reply = |write| {
            reply_with(
                &settings(Theme::default(), ClipboardAccess::Allow, write),
                b"\x1b[c",
            )
        };
        assert_eq!(reply(ClipboardAccess::Deny), b"\x1b[?62;22c");
        assert_eq!(reply(ClipboardAccess::Ask), b"\x1b[?62;22;52c");
    }

    #[test]
    fn xtversion_names_benches_and_its_version() {
        let expected = format!("\x1bP>|benches {}\x1b\\", env!("CARGO_PKG_VERSION"));
        assert_eq!(reply_to(Theme::default(), b"\x1b[>q"), expected.as_bytes());
    }

    #[test]
    fn enquiry_gets_no_answer() {
        assert_eq!(reply_to(Theme::default(), b"\x05"), b"");
    }

    #[test]
    fn size_queries_report_cells_and_pixels() {
        assert_eq!(reply_to(Theme::default(), b"\x1b[14t"), b"\x1b[4;432;720t");
        assert_eq!(reply_to(Theme::default(), b"\x1b[16t"), b"\x1b[6;18;9t");
        assert_eq!(reply_to(Theme::default(), b"\x1b[18t"), b"\x1b[8;24;80t");
        assert_eq!(
            reply_to(Theme::default(), b"\x1b[?2048h"),
            b"\x1b[48;24;80;432;720t"
        );
    }

    #[test]
    fn a_resize_is_reported_in_band_once_mode_2048_is_set() {
        let allow = ClipboardAccess::Allow;
        let (mut terminal, replies) = session(&settings(Theme::default(), allow, allow));
        terminal.vt_write(b"\x1b[?2048h");
        replies.try_iter().for_each(drop);
        terminal.resize(100, 30, 10, 20).unwrap();
        assert_eq!(
            replies.try_iter().flatten().collect::<Vec<_>>(),
            b"\x1b[48;30;100;600;1000t"
        );
    }

    #[test]
    fn a_program_registers_glyphs_until_the_terminal_is_reset() {
        let allow = ClipboardAccess::Allow;
        let (mut terminal, replies) = session(&settings(Theme::default(), allow, allow));
        let mut claim = Claim::default();
        let mut send = |output: &str| {
            let mut output = output.as_bytes().to_vec();
            claim.claim(&mut output);
            terminal.vt_write(&output);
            let replies: Vec<u8> = replies.try_iter().flatten().collect();
            let glyphs = SessionEffects::of(&mut terminal).unwrap().glyphs.len();
            (String::from_utf8(replies).unwrap(), glyphs)
        };
        // A program takes a device attributes reply that comes first to mean there is no support.
        let (reply, _) = send("\x1b_25a1;s\x1b\\\x1b[c");
        assert_eq!(reply, "\x1b_25a1;s;fmt=vg,glyf\x1b\\\x1b[?62;22;52c");
        let register =
            |payload: &str| format!("\x1b_25a1;r;cp=100000;fmt=vg;vb=0,0,9,9;{payload}\x1b\\");
        // The longest payload, in outputs as long as a PTY gives.
        let longest = format!("fill=nonzero,fg:M0 0{}", " ".repeat(32 * 1024 - 20));
        let longest = register(&longest);
        let (start, rest) = longest.split_at(1000);
        assert_eq!(send(start), (String::new(), 0));
        assert_eq!(
            send(rest),
            ("\x1b_25a1;r;cp=100000;status=0\x1b\\".to_owned(), 1)
        );
        let (reply, _) = send(&register(&"M".repeat(200_000)));
        assert!(reply.contains("reason=payload_too_large"), "{reply}");
        assert_eq!(send("\x1bc"), (String::new(), 0));
    }

    #[test]
    fn the_colour_scheme_follows_the_background_luminance() {
        let light = Theme {
            background: Rgb {
                r: 0xfa,
                g: 0xfa,
                b: 0xfa,
            },
            ..Theme::default()
        };
        assert_eq!(reply_to(Theme::default(), b"\x1b[?996n"), b"\x1b[?997;1n");
        assert_eq!(reply_to(light, b"\x1b[?996n"), b"\x1b[?997;2n");
    }

    #[test]
    fn a_reloaded_config_changes_the_answers() {
        let allow = ClipboardAccess::Allow;
        let (mut terminal, replies) = session(&settings(Theme::default(), allow, allow));
        SessionEffects::of(&mut terminal)
            .unwrap()
            .configure(&settings(Theme::default(), allow, ClipboardAccess::Deny));
        terminal.vt_write(b"\x1b[c");
        assert_eq!(
            replies.try_iter().flatten().collect::<Vec<_>>(),
            b"\x1b[?62;22c"
        );
    }

    const DUPLICATED_COMMAND: &[u8] =
        b"\x1b]133;A\x07\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07\x1b]133;C\x07out\r\n\
          \x1b]133;D;2\x07\x1b]133;D;2\x07";

    fn finished_by(bytes: &[u8], threshold: Option<Duration>) -> Vec<(bool, bool)> {
        let allow = ClipboardAccess::Allow;
        let settings = TerminalSettings {
            command_finish_after: threshold,
            ..settings(Theme::default(), allow, allow)
        };
        let (mut terminal, _) = session(&settings);
        terminal.vt_write(bytes);
        let effects = SessionEffects::of(&mut terminal).unwrap();
        std::mem::take(&mut effects.reported.finished)
            .iter()
            .map(|command| (command.failed, command.long))
            .collect()
    }

    #[test]
    fn duplicate_marks_finish_a_command_once() {
        assert_eq!(
            finished_by(DUPLICATED_COMMAND, Some(Duration::ZERO)),
            [(true, true)]
        );
    }

    #[test]
    fn only_a_command_past_the_threshold_is_long() {
        let hour = Some(Duration::from_secs(3600));
        assert_eq!(finished_by(DUPLICATED_COMMAND, hour), [(true, false)]);
        assert_eq!(finished_by(DUPLICATED_COMMAND, None), [(true, false)]);
    }

    #[test]
    fn a_finish_without_a_start_or_an_exit_code_is_not_a_failure() {
        assert!(finished_by(b"\x1b]133;D;0\x07", Some(Duration::ZERO)).is_empty());
        assert_eq!(
            finished_by(b"\x1b]133;C\x07\x1b]133;D\x07", Some(Duration::ZERO)),
            [(false, true)]
        );
    }

    #[test]
    fn a_prompt_counts_as_redrawn_once_and_only_before_a_command() {
        let allow = ClipboardAccess::Allow;
        let (mut terminal, _) = session(&settings(Theme::default(), allow, allow));
        let mut redrawn_by = |asked: bool, output: &[u8]| {
            SessionEffects::of(&mut terminal).unwrap().redrawing_prompt |= asked;
            terminal.vt_write(output);
            let effects = SessionEffects::of(&mut terminal).unwrap();
            std::mem::take(&mut effects.reported).prompt_redrawn
        };
        assert!(!redrawn_by(false, b"\x1b]133;A\x07"));
        assert!(!redrawn_by(true, b"\x1b[4S"));
        assert!(redrawn_by(false, b"\x1b]133;A\x07"));
        assert!(!redrawn_by(false, b"\x1b]133;A\x07"));
        assert!(!redrawn_by(true, b"\x1b]133;C\x07out\x1b]133;A\x07"));
        assert!(!redrawn_by(true, b"\x1b]133;A\x07\x1b]133;C\x07out"));
    }

    #[test]
    fn a_full_reset_reports_the_cleared_title_and_directory() {
        let allow = ClipboardAccess::Allow;
        let (mut terminal, _) = session(&settings(Theme::default(), allow, allow));
        terminal.vt_write(b"\x1b]2;vim\x07\x1b]7;file:///tmp\x07");
        let effects = SessionEffects::of(&mut terminal).unwrap();
        std::mem::take(&mut effects.reported);
        terminal.vt_write(b"\x1bc");
        let reported = &SessionEffects::of(&mut terminal).unwrap().reported;
        assert!(reported.title_changed && reported.pwd_changed);
        assert_eq!(terminal.title().unwrap(), b"");
    }

    #[test]
    fn a_program_state_lasts_as_long_as_it_holds() {
        use ProgramState::{Blocked, Done, Error, Idle, Working};
        let allow = ClipboardAccess::Allow;
        for (input, want) in [
            ("\x1b]7501;state=idle\x07", Some(Idle)),
            ("\x1b]7501;state=working\x07", Some(Working)),
            ("\x1b]7501;state=blocked:kind=question\x07", Some(Blocked)),
            // A part of the program doesn't speak for the whole.
            (
                "\x1b]7501;state=working\x07\x1b]7501;state=error:id=build\x07\x1b]7501;state=clear:id=build\x07",
                Some(Working),
            ),
            ("\x1b]7501;state=working\x07\x1b]7501;state=clear\x07", None),
            ("\x1b]7501;state=working\x07\x1bc", None),
            // The next prompt, as after a crash.
            ("\x1b]7501;state=working\x07\x1b]133;A\x07", None),
            ("\x1b]7501;state=blocked\x07\x1b]133;A\x07", None),
            ("\x1b]7501;state=done\x07\x1b]133;A\x07", Some(Done)),
            ("\x1b]7501;state=error\x07\x1b]133;A\x07", Some(Error)),
            // The next command.
            ("\x1b]7501;state=done\x07\x1b]133;A\x07\x1b]133;C\x07", None),
        ] {
            let (mut terminal, _) = session(&settings(Theme::default(), allow, allow));
            terminal.vt_write(input.as_bytes());
            let effects = SessionEffects::of(&mut terminal).unwrap();
            assert_eq!(effects.program_state, want, "{input:?}");
        }
    }

    #[test]
    fn a_full_reset_abandons_the_running_command() {
        assert!(
            finished_by(b"\x1b]133;C\x07\x1bc\x1b]133;D;1\x07", Some(Duration::ZERO)).is_empty()
        );
    }

    #[test]
    fn the_first_start_times_the_command() {
        let now = Instant::now();
        let mut timer = CommandTimer::default();
        timer.start(now);
        timer.start(now + Duration::from_secs(9));
        let threshold = Some(Duration::from_secs(5));
        let finished = timer
            .finish(now + Duration::from_secs(10), Some(0), threshold)
            .unwrap();
        assert!(finished.long);
        assert!(
            timer
                .finish(now + Duration::from_secs(11), Some(0), threshold)
                .is_none()
        );
    }

    /// What the UI and the program would receive after `input` is written to a terminal with the given access.
    fn clipboard_session(
        read: ClipboardAccess,
        write: ClipboardAccess,
        input: &[u8],
    ) -> (Vec<Event>, Vec<u8>) {
        let (mut terminal, replies) = session(&settings(Theme::default(), read, write));
        terminal.vt_write(input);
        let effects = SessionEffects::of(&mut terminal).unwrap();
        (
            std::mem::take(&mut effects.reported.clipboard),
            replies.try_iter().flatten().collect(),
        )
    }

    const WRITE_HI: &[u8] = b"\x1b]52;c;aGk=\x07";
    const READ: &[u8] = b"\x1b]52;c;?\x07";

    /// A program in Kitty's paste event mode (5522) is told of a paste, then reads it with the
    /// event's password; the user pasted, so no setting or prompt stands in the way.
    #[test]
    fn a_program_reading_its_paste_event_gets_the_pasted_text() {
        for read in [
            ClipboardAccess::Deny,
            ClipboardAccess::Ask,
            ClipboardAccess::Allow,
        ] {
            let (mut terminal, replies) = session(&settings(Theme::default(), read, read));
            terminal.vt_write(b"\x1b[?5522h");
            assert!(SessionEffects::paste(&mut terminal, "hi", false).unwrap());
            let event = String::from_utf8(replies.try_iter().flatten().collect()).unwrap();
            let password = event
                .split(":pw=")
                .nth(1)
                .and_then(|rest| rest.split(['\x1b', ';', ':']).next())
                .unwrap();
            // A read of text/plain by a program named "app".
            terminal.vt_write(
                format!("\x1b]5522;type=read:id=r:name=YXBw:pw={password};dGV4dC9wbGFpbg==\x1b\\")
                    .as_bytes(),
            );
            let reply = String::from_utf8(replies.try_iter().flatten().collect()).unwrap();
            assert!(reply.contains(";aGk=\x1b\\"), "{read:?}: {reply:?}");
            let effects = SessionEffects::of(&mut terminal).unwrap();
            assert!(effects.reported.clipboard.is_empty(), "{read:?}");
        }
    }

    #[test]
    fn an_osc_52_write_reaches_the_ui_when_allowed() {
        let (events, replies) =
            clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Allow, WRITE_HI);
        assert!(
            matches!(&events[..], [Event::ClipboardWrite { text, primary: false, ask: false }] if text == "hi")
        );
        assert!(replies.is_empty());
    }

    #[test]
    fn an_osc_52_write_waits_for_the_user_when_asking() {
        let (events, _) = clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Ask, WRITE_HI);
        assert!(
            matches!(&events[..], [Event::ClipboardWrite { text, ask: true, .. }] if text == "hi")
        );
    }

    #[test]
    fn a_denied_osc_52_write_goes_nowhere() {
        let (events, _) = clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Deny, WRITE_HI);
        assert!(events.is_empty());
    }

    #[test]
    fn an_osc_52_read_is_held_for_the_ui_with_no_reply_yet() {
        let (events, replies) =
            clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Allow, READ);
        assert!(matches!(
            &events[..],
            [Event::ClipboardRead { ask: true, .. }]
        ));
        assert!(replies.is_empty());
    }

    #[test]
    fn an_osc_52_read_goes_ahead_without_asking_when_allowed() {
        let (events, _) = clipboard_session(ClipboardAccess::Allow, ClipboardAccess::Allow, READ);
        assert!(matches!(
            &events[..],
            [Event::ClipboardRead { ask: false, .. }]
        ));
    }

    #[test]
    fn a_denied_osc_52_read_gets_an_empty_clipboard() {
        let (events, replies) =
            clipboard_session(ClipboardAccess::Deny, ClipboardAccess::Allow, READ);
        assert!(events.is_empty());
        assert_eq!(replies, b"\x1b]52;c;\x07");
    }

    #[test]
    fn an_osc_5522_read_says_which_types_it_wants() {
        // `. image/png text/html` in base64.
        let read = b"\x1b]5522;type=read:id=r;LiBpbWFnZS9wbmcgdGV4dC9odG1s\x07";
        let (events, replies) =
            clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Allow, read);
        let [Event::ClipboardRead { read, ask: true }] = &events[..] else {
            panic!("{} events", events.len());
        };
        let wanted = read.wanted();
        assert_eq!(wanted.mimes, ["image/png", "text/html"]);
        assert!(wanted.list);
        assert!(replies.is_empty());
    }

    #[test]
    fn listing_the_types_needs_no_permission_unless_reads_are_denied() {
        let list = b"\x1b]5522;type=read;Lg==\x07";
        let (events, _) = clipboard_session(ClipboardAccess::Ask, ClipboardAccess::Allow, list);
        assert!(matches!(
            &events[..],
            [Event::ClipboardRead { ask: false, .. }]
        ));
        let (events, replies) =
            clipboard_session(ClipboardAccess::Deny, ClipboardAccess::Allow, list);
        assert!(events.is_empty());
        assert_eq!(replies, b"\x1b]5522;type=read:status=EPERM\x07");
    }

    #[test]
    fn a_read_of_no_types_is_answered() {
        let (events, replies) = clipboard_session(
            ClipboardAccess::Ask,
            ClipboardAccess::Allow,
            b"\x1b]5522;type=read\x07",
        );
        assert!(events.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&replies),
            "\x1b]5522;type=read:status=OK\x07\x1b]5522;type=read:status=DONE\x07"
        );
    }

    #[test]
    fn a_held_read_does_not_swallow_later_replies() {
        let (_, replies) = clipboard_session(
            ClipboardAccess::Ask,
            ClipboardAccess::Allow,
            b"\x1b]52;c;?\x07\x1b[c",
        );
        assert!(replies.starts_with(b"\x1b[?"), "{replies:?}");
    }
}
