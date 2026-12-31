use std::time::Instant;

use super::{Command, Message, Model, PaneId, TurnId};

pub(crate) use epicradle_types::config::{VoiceKey, VoiceSettings as Settings};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    #[default]
    Idle,
    Recording,
    Processing,
    Speaking,
    Narrating,
}

pub(crate) fn speaker_sample(s: &Settings) -> &'static str {
    if s.ssml_breaks {
        "epiCradle speech is working. Here is a sentence.\n\nHere is a paragraph. <break time=\"500ms\"/> And a half-second break."
    } else if s.sentence_pause_ms.is_some() || s.paragraph_pause_ms.is_some() {
        "epiCradle speech is working. Here is a sentence.\n\nHere is a paragraph."
    } else {
        "epiCradle speech is working."
    }
}

impl Voice {
    pub(super) fn key_name(&self) -> &'static str {
        match self.settings.key {
            VoiceKey::CtrlV => "Ctrl+V",
            VoiceKey::Space => "Space",
            VoiceKey::RightAlt => "Right Option",
        }
    }

    pub fn reset(&mut self) {
        self.preview.clear();
        self.polishing = None;
        self.stopped = None;
        self.phase = Phase::Idle;
        self.auto_send = false;
        self.target = None;
    }

    pub(super) fn recording_in_overlay(&self) -> bool {
        self.target.as_ref().is_some_and(|t| *t != Target::Composer)
    }

    pub fn label(&self) -> String {
        if self.phase == Phase::Idle && self.loading.contains(&true) {
            return format!(
                "Loading model · {} · ",
                if self.loading[0] { "STT" } else { "TTS" }
            );
        }
        match self.phase {
            Phase::Idle => String::new(),
            Phase::Recording => {
                let action = if self.auto_send { "send" } else { "review" };
                let loading =
                    if self.loading[0] || (self.backend.is_empty() && self.details[0].is_empty()) {
                        "Loading model · "
                    } else {
                        ""
                    };
                format!(
                    "Recording · {loading}{} to {action} · Esc discard · ",
                    if self.settings.key == VoiceKey::Space {
                        "Release held Space or tap Space"
                    } else {
                        self.key_name()
                    }
                )
            }
            Phase::Processing if self.polishing.is_some() => {
                "Polishing with Lite · Esc cancel · ".into()
            }
            Phase::Processing => "Transcribing · Esc cancel · ".into(),
            Phase::Speaking if self.preview.is_empty() => "Preparing summary · Esc stop · ".into(),
            Phase::Speaking => "Speaking summary · Esc stop · ".into(),
            Phase::Narrating => "Think aloud · Esc stop · ".into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Voice {
    pub settings: Settings,
    pub phase: Phase,
    pub auto_send: bool,
    target: Option<Target>,
    pub preview: String,
    pub polishing: Option<Instant>,
    stopped: Option<Instant>,
    pub last_latency: String,
    pub loading: [bool; 2],
    pub details: [String; 2],
    pub stt_models: Vec<String>,
    pub tts_models: Vec<String>,
    pub speakers: Vec<String>,
    pub languages: Vec<String>,
    pub discovering: bool,
    pub backend: String,
    pub answer: Option<(TurnId, String)>,
}

impl Model {
    pub(super) fn set_think_aloud(&mut self, enabled: bool) -> Vec<Command> {
        self.voice.settings.think_aloud = enabled;
        if enabled {
            return self.load_voice(true);
        }
        self.stop_narration()
    }

    pub(super) fn stop_narration(&mut self) -> Vec<Command> {
        if self.voice.phase == Phase::Narrating {
            self.voice.reset();
            return vec![Command::CancelVoice];
        }
        vec![]
    }

    pub(super) fn stop_speaking(&mut self) -> Vec<Command> {
        self.voice.answer = None;
        if self.voice.phase == Phase::Speaking {
            self.voice.reset();
            return vec![Command::CancelVoice];
        }
        vec![]
    }

    pub(super) fn stop_voice_service(&mut self) -> Vec<Command> {
        let mut commands = vec![];
        if self.voice.settings.background {
            if self.voice.phase != Phase::Idle {
                self.voice.reset();
                commands.push(Command::CancelVoice);
            }
            self.voice.loading = [false; 2];
            // Merely reopening the menu should not relaunch a stopped worker.
            self.voice.details = ["On demand".into(), "On demand".into()];
        }
        commands.push(Command::StopVoiceService);
        commands
    }

    pub(super) fn voice_command(&mut self, args: &str) -> Vec<Command> {
        if args.trim() == "timing" {
            self.voice_page(super::PalettePage::VoiceTiming, 0);
            return vec![];
        }
        if args.trim().is_empty() {
            self.voice_page(super::PalettePage::Voice, 0);
            self.voice.discovering = true;
            let mut cmds = vec![Command::DiscoverVoice];
            for tts in [false, true] {
                let i = usize::from(tts);
                if !self.voice.loading[i] && self.voice.details[i].is_empty() {
                    cmds.extend(self.load_voice(tts));
                }
            }
            return cmds;
        }
        let key_name = self.voice.key_name();
        let settings = &mut self.voice.settings;
        let parts = args.split_whitespace().collect::<Vec<_>>();
        let switch = |on| if on { "on" } else { "off" };
        let mut commands = vec![];
        let mut note = match parts.as_slice() {
            ["start"] => return self.set_background(true),
            ["stop"] => return self.stop_voice_service(),
            ["background", val @ ("on" | "off")] => {
                return self.set_background(*val == "on");
            }
            ["save"] => return vec![Command::SaveVoice],
            ["key", key @ ("ctrl-v" | "space" | "right-alt")] => {
                settings.key = match *key {
                    "space" => VoiceKey::Space,
                    "right-alt" => VoiceKey::RightAlt,
                    _ => VoiceKey::CtrlV,
                };
                match settings.key {
                    VoiceKey::Space => "Tap Space in an empty field to toggle recording. Hold Space at the cursor in terminals with key repeat and release events. Ctrl+V also works.".into(),
                    VoiceKey::RightAlt => "Tap Right Option to toggle recording in terminals with Kitty modifier events. Ctrl+V also works.".into(),
                    VoiceKey::CtrlV => "Ctrl+V starts and finishes dictation.".into(),
                }
            }
            ["send", val @ ("on" | "off")] => {
                settings.send = *val == "on";
                if !settings.send {
                    self.voice.auto_send = false;
                }
                format!(
                    "Automatic send {val}. With an empty composer, finishing a recording sends or queues the transcript when enabled."
                )
            }
            ["polish", val @ ("on" | "off")] => {
                settings.polish = *val == "on";
                format!(
                    "Dictation polish {val}. When enabled, the Lite model receives dictated text before review."
                )
            }
            ["think", val @ ("on" | "off")] => {
                commands.extend(self.set_think_aloud(*val == "on"));
                format!(
                    "Think aloud {val}. Read visible progress updates locally before tool calls."
                )
            }
            ["tts", val @ ("on" | "off")] => {
                settings.tts = *val == "on";
                if self.voice.settings.tts {
                    commands.extend(self.load_voice(true));
                } else {
                    commands.extend(self.stop_speaking());
                }
                format!(
                    "Speech {val}. Short replies play locally. Longer replies use Lite with a local fallback."
                )
            }
            ["stt", policy @ ("nano" | "auto")] => {
                settings.fast_stt = *policy == "nano";
                settings.stt_model = None;
                commands.extend(self.load_voice(false));
                format!("Transcription model preference · {policy} (next recording)")
            }
            ["pauses", val @ ("on" | "off")] => {
                settings.detect_pauses = *val == "on";
                format!("Split dictation at pauses {val}")
            }
            ["clean", val @ ("on" | "off")] => {
                settings.clean = *val == "on";
                format!("Local transcript cleanup {val}")
            }
            ["language", code]
                if *code == "auto"
                    || (code.len() == 2 && code.bytes().all(|c| c.is_ascii_lowercase())) =>
            {
                settings.language = (*code).into();
                format!("Dictation language {code}")
            }
            ["voice" | "speaker", name]
                if name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') =>
            {
                settings.voice = (*name).into();
                format!("Kokoro voice {name}")
            }
            ["speed", value]
                if let Ok(speed) = value.parse::<f32>()
                    && (0.5..=2.0).contains(&speed) =>
            {
                settings.speed = speed;
                format!("Speech speed {value}×")
            }
            _ => format!(
                "{}{key_name} starts and finishes dictation. Esc cancels. /voice stop shuts down shared speech. /voice save stores these defaults globally.\n/voice key ctrl-v|space|right-alt · /voice send on|off ({})\n/voice stt nano|auto ({}) · /voice language auto|en|… ({}) · clean on|off ({}) · pauses on|off ({})\n/voice polish on|off ({}) · tts on|off ({}) · TTS model ({}) · /voice think on|off ({})\n/voice speaker NAME ({}) · speed 0.5–2 ({})\nPolish sends your transcript to Lite before review. TTS can send longer replies to Lite for a spoken summary.",
                if args.trim() == "status" {
                    ""
                } else {
                    "Invalid voice setting. "
                },
                switch(settings.send),
                settings.recognizer(),
                settings.language,
                switch(settings.clean),
                switch(settings.detect_pauses),
                switch(settings.polish),
                switch(settings.tts),
                settings.synthesizer(),
                switch(settings.think_aloud),
                settings.voice,
                settings.speed
            ),
        };
        if args.trim() == "status" {
            for (_, row) in self.voice.rows("", true) {
                note.push('\n');
                note.push_str(&row);
            }
            for detail in [&self.voice.backend, &self.voice.last_latency] {
                if !detail.is_empty() {
                    note.push('\n');
                    note.push_str(detail);
                }
            }
        }
        commands.extend(self.update(Message::SystemNotice(note)));
        commands
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Composer,
    Denial(super::ToolCallId),
    Answer(Option<super::ToolCallId>),
    Sessions,
    Palette(super::PalettePage),
    Filter(super::InspectorTab),
    Source(String),
}

struct Input<'a> {
    target: Target,
    before: &'a str,
    after: &'a str,
    selected: bool,
}

impl<'a> Input<'a> {
    fn append(target: Target, text: &'a str) -> Self {
        Self {
            target,
            before: text,
            after: "",
            selected: false,
        }
    }
}

/// Identifies the ordinary space inserted on key down. Only undo that space on repeat.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SpaceAnchor(Target, usize, usize);

impl Model {
    fn voice_input(&self) -> Option<Input<'_>> {
        if !self.window_focused {
            return None;
        }
        let field = if let Some(q) = &self.pending_question {
            Input::append(
                Target::Answer(self.pending_approval.as_ref().map(|a| a.call_id)),
                &q.typed,
            )
        } else if let Some(a) = &self.pending_approval {
            Input::append(Target::Denial(a.call_id), self.denial_note.as_deref()?)
        } else if self.inbox_modal_open {
            return None;
        } else if self.sessions_modal_open {
            Input::append(Target::Sessions, &self.sessions_query)
        } else if self.palette_open {
            Input::append(Target::Palette(self.palette_page), &self.palette_query)
        } else if let Some(browser) = &self.browser {
            let (path, before, after, selected) = browser.voice_input();
            Input {
                target: path.map_or(Target::Filter(self.inspector_tab), |p| {
                    Target::Source(p.to_owned())
                }),
                before,
                after,
                selected,
            }
        } else {
            let (before, after) = self.input.split_at(self.cursor_byte);
            Input {
                target: Target::Composer,
                before,
                after,
                selected: false,
            }
        };
        Some(field)
    }

    pub(crate) fn voice_target_changed(&self) -> bool {
        self.voice.target.as_ref().is_some_and(|target| {
            self.voice_input()
                .is_none_or(|field| &field.target != target)
        })
    }

    pub(crate) fn space_dictates(&self) -> bool {
        self.voice.settings.key == VoiceKey::Space
            && self.voice_input().is_some_and(|field| {
                self.voice.phase == Phase::Recording
                    || (field.before.is_empty()
                        && field.after.is_empty()
                        && !field.selected
                        && self
                            .pending_question
                            .as_ref()
                            .is_none_or(|q| q.options.is_empty()))
            })
    }

    pub(crate) fn space_anchor(&self, inserted: bool) -> Option<SpaceAnchor> {
        let field = self.voice_input()?;
        if field.selected
            || self
                .pending_question
                .as_ref()
                .is_some_and(|q| q.typed.is_empty() && !q.options.is_empty())
        {
            return None;
        }
        let before = if inserted {
            field.before.strip_suffix(' ')?
        } else {
            field.before
        };
        Some(SpaceAnchor(field.target, before.len(), field.after.len()))
    }

    pub(super) fn dictate(&mut self) -> Vec<Command> {
        match self.voice.phase {
            Phase::Recording => {
                self.voice.phase = Phase::Processing;
                self.voice.stopped = Some(Instant::now());
                vec![Command::FinishRecording]
            }
            Phase::Processing => vec![],
            _ => {
                let Some(field) = self.voice_input() else {
                    return vec![];
                };
                let composer = field.target == Target::Composer;
                self.voice.target = Some(field.target);
                self.voice.auto_send =
                    composer && self.voice.settings.send && self.input.is_empty();
                self.voice.preview.clear();
                self.voice.phase = Phase::Recording;
                if composer {
                    self.active_pane = PaneId::Composer;
                }
                vec![Command::Record]
            }
        }
    }

    pub(super) fn voice_result(
        &mut self,
        result: Result<Option<(String, bool)>, String>,
    ) -> Vec<Command> {
        let phase = self.voice.phase;
        let auto_send = self.voice.auto_send;
        let target = self.voice.target.take();
        if let Some(stopped) = self.voice.stopped
            && matches!(result, Ok(Some(_)))
        {
            let now = Instant::now();
            let final_ms = self
                .voice
                .polishing
                .unwrap_or(now)
                .duration_since(stopped)
                .as_millis();
            let polish_ms = self
                .voice
                .polishing
                .map_or(0, |start| now.duration_since(start).as_millis());
            self.voice.last_latency =
                format!("Last stop to text · local {final_ms} ms · Lite polish {polish_ms} ms");
        }
        self.voice.reset();
        match result {
            Ok(Some((text, fallback))) if matches!(phase, Phase::Processing | Phase::Recording) => {
                let Some(field) = self.voice_input() else {
                    return vec![];
                };
                let text = text.trim();
                if Some(&field.target) != target.as_ref() || text.is_empty() {
                    return vec![];
                }
                let composer = field.target == Target::Composer;
                let multiline = composer || matches!(field.target, Target::Source(_));
                let mut insertion = if multiline {
                    text.to_owned()
                } else {
                    text.replace(['\r', '\n'], " ")
                };
                if field.after.starts_with(char::is_alphanumeric) {
                    insertion.push(' ');
                }
                if field.before.ends_with(|c: char| !c.is_whitespace()) {
                    if multiline {
                        insertion.insert(0, ' ');
                    } else {
                        // Single-line fields trim pasted text. Type a separator first,
                        // keeping only the final search request from the paste below.
                        let _ = self.update(Message::InputChar(' '));
                    }
                }
                // Only explicit stops can send. Never run a dictated slash command,
                // save a draft, or send unrelated text typed while waiting.
                let send = auto_send
                    && phase == Phase::Processing
                    && !fallback
                    && self.input.is_empty()
                    && composer
                    && !text.starts_with(['/', '#'])
                    && !text.starts_with(r"\#")
                    && !text.ends_with('\\');
                let commands = self.update(Message::Paste(insertion));
                if send {
                    return self.update(Message::Submit);
                }
                self.status_line = if fallback && self.voice.settings.polish {
                    "Polish unavailable · review original dictation"
                } else if !composer {
                    "Dictation inserted · review before confirming"
                } else {
                    "Review dictation · Enter sends"
                }
                .into();
                commands
            }
            Err(err) if phase != Phase::Idle => {
                self.update(Message::SystemNotice(format!("Voice · {err}")))
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{PendingQuestion, workers::tests::model};
    use epicradle_types::QuestionOption;

    fn transcript(s: &str) -> Message {
        Message::VoiceResult(Ok(Some((s.into(), false))))
    }

    #[test]
    fn space_dictates_to_filters_without_sending_or_changing_the_chat() {
        for open in [
            Message::TogglePalette,
            Message::OpenSessionsModal,
            Message::BrowseInspector,
        ] {
            let mut m = model();
            m.voice.settings.key = VoiceKey::Space;
            m.voice.settings.send = true;
            m.update(Message::Paste("draft".into()));
            m.update(open);
            assert_eq!(m.update(Message::InputChar(' ')), vec![Command::Record]);
            assert_eq!(
                m.update(Message::InputChar(' ')),
                vec![Command::FinishRecording]
            );
            let commands = m.update(transcript("first\nsecond"));
            assert_eq!(m.voice_input().unwrap().before, "first second");
            m.update(Message::Dictate);
            m.update(Message::Dictate);
            m.update(transcript("third"));
            assert_eq!(m.voice_input().unwrap().before, "first second third");
            assert_eq!(m.input, "draft");
            assert!(
                commands
                    .iter()
                    .all(|c| matches!(c, Command::SearchSessions(_)))
            );
        }
    }

    #[test]
    fn questions_keep_choice_shortcuts_and_accept_literal_dictation() {
        let mut m = model();
        m.voice.settings.key = VoiceKey::Space;
        m.voice.settings.send = true;
        m.pending_question = Some(PendingQuestion::new("Why?".into(), vec![], false, None));
        assert_eq!(m.update(Message::InputChar(' ')), vec![Command::Record]);
        m.update(Message::Dictate);
        assert_eq!(m.update(transcript("because")).len(), 0);
        assert_eq!(m.pending_question.as_ref().unwrap().typed, "because");
        m.pending_question = Some(PendingQuestion::new(
            "Pick".into(),
            vec![QuestionOption {
                label: "one".into(),
                description: None,
            }],
            true,
            None,
        ));
        assert_eq!(m.update(Message::InputChar(' ')).len(), 0);
        assert!(m.pending_question.as_ref().unwrap().picked.contains(&0));
        assert_eq!(m.update(Message::Dictate), vec![Command::Record]);
        m.update(Message::Dictate);
        assert_eq!(m.update(transcript("1 alternative")).len(), 0);
        assert_eq!(m.pending_question.unwrap().typed, "1 alternative");
        assert_eq!(m.input, "");
    }

    #[test]
    fn leaving_a_field_cancels_dictation_even_while_processing() {
        let mut m = model();
        m.update(Message::TogglePalette);
        m.update(Message::Dictate);
        m.update(Message::Dictate);
        assert_eq!(
            m.update(Message::CancelOrDismiss),
            vec![Command::CancelVoice]
        );
        assert!(m.palette_open);
        m.update(Message::Dictate);
        assert!(
            m.update(Message::TogglePalette)
                .contains(&Command::CancelVoice)
        );
        m.update(transcript("late"));
        assert_eq!(m.input, "");
        assert_eq!(m.palette_query, "");
    }
}
