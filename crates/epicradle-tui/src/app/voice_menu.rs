//! Voice controls share the searchable, keyboard and mouse accessible palette.
use super::{Command, ListState, Model, PalettePage, voice::Voice};
use epicradle_types::config::VoiceKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Key,
    Stt,
    Language,
    Clean,
    Pauses,
    Timing,
    Onset,
    Prepare,
    Endpoint,
    Cap,
    Sentence,
    Paragraph,
    Breaks,
    Polish,
    Send,
    Speak,
    Think,
    Tts,
    Speaker,
    Speed,
    Test,
    Background,
    StopService,
    PreloadStt,
    PreloadTts,
    Idle,
    Resident,
    #[cfg(target_os = "macos")]
    Login,
    Save,
}

impl Field {
    pub fn is_timing(self) -> bool {
        matches!(
            self,
            Self::Onset
                | Self::Prepare
                | Self::Endpoint
                | Self::Cap
                | Self::Sentence
                | Self::Paragraph
                | Self::Breaks
        )
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Key => "Recording key",
            Self::Stt => "Speech to text (STT)",
            Self::Language => "Dictation language",
            Self::Clean => "Remove fillers locally",
            Self::Pauses => "Split at pauses",
            Self::Timing => "Speech timing",
            Self::Onset => "Speech onset (ms)",
            Self::Prepare => "Prepare after (ms)",
            Self::Endpoint => "End after silence (ms)",
            Self::Cap => "Max segment (seconds)",
            Self::Sentence => "Sentence pause (ms)",
            Self::Paragraph => "Paragraph pause (ms)",
            Self::Breaks => "SSML break tags",
            Self::Polish => "Polish with Lite",
            Self::Send => "Auto-send dictation",
            Self::Speak => "Speak final summaries",
            Self::Think => "Think aloud (local)",
            Self::Tts => "Text to speech (TTS)",
            Self::Speaker => "Speaker",
            Self::Speed => "Speech speed",
            Self::Test => "Test speaker",
            Self::StopService => "Stop shared service",
            Self::Background => "Background service",
            Self::PreloadStt => "Preload STT",
            Self::PreloadTts => "Preload TTS",
            Self::Idle => "Idle timeout",
            Self::Resident => "Keep resident",
            #[cfg(target_os = "macos")]
            Self::Login => "Start at login",
            Self::Save => "Save as global defaults",
        }
    }
}

impl Voice {
    fn timing_value(&self, field: Field) -> String {
        let s = &self.settings;
        match field {
            Field::Onset => s.speech_onset_ms.to_string(),
            Field::Prepare => s.prepare_after_ms.to_string(),
            Field::Endpoint => s.endpoint_ms.to_string(),
            Field::Cap => s.max_utterance_seconds.to_string(),
            Field::Sentence => s
                .sentence_pause_ms
                .map_or_else(|| "Natural".into(), |v| v.to_string()),
            Field::Paragraph => s
                .paragraph_pause_ms
                .map_or_else(|| "Inherit".into(), |v| v.to_string()),
            _ => unreachable!(),
        }
    }

    // Epichord rounds up to 10 ms before comparing turn boundaries.
    fn valid_timing(&self, field: Field, value: u32) -> bool {
        let s = &self.settings;
        let frames = value.div_ceil(10);
        let cap = s.max_utterance_seconds.saturating_mul(100);
        match field {
            Field::Onset => frames > 0 && frames < cap,
            Field::Prepare => frames < s.endpoint_ms.div_ceil(10),
            Field::Endpoint => frames > s.prepare_after_ms.div_ceil(10) && frames < cap,
            Field::Cap => {
                (1..=3600).contains(&value)
                    && s.speech_onset_ms.max(s.endpoint_ms).div_ceil(10) < value * 100
            }
            Field::Sentence | Field::Paragraph => value <= 60000,
            _ => false,
        }
    }

    pub(super) fn rows(&self, filter: &str, timing: bool) -> Vec<(Field, String)> {
        let s = &self.settings;
        let on = |enabled| if enabled { "On" } else { "Off" };
        let idle = format!("{} min", s.idle_minutes);
        let speed = format!("{}×", s.speed);
        let query = filter.trim().to_lowercase();
        if timing {
            return [
                Field::Pauses,
                Field::Onset,
                Field::Prepare,
                Field::Endpoint,
                Field::Cap,
                Field::Sentence,
                Field::Paragraph,
                Field::Breaks,
            ]
            .into_iter()
            .map(|field| {
                let value = match field {
                    Field::Pauses => on(s.detect_pauses).to_owned(),
                    Field::Breaks => on(s.ssml_breaks).to_owned(),
                    _ => self.timing_value(field),
                };
                (field, format!("{:<26} {value}", field.title()))
            })
            .filter(|(_, label)| label.to_lowercase().contains(&query))
            .collect();
        }
        [
            (Field::Key, self.key_name()),
            (Field::Stt, s.recognizer()),
            (Field::Language, &s.language),
            (Field::Clean, on(s.clean)),
            (Field::Pauses, on(s.detect_pauses)),
            (Field::Timing, "Adjust…"),
            (Field::Polish, on(s.polish)),
            (Field::Send, on(s.send)),
            (Field::Speak, on(s.tts)),
            (Field::Think, on(s.think_aloud)),
            (Field::Tts, s.synthesizer()),
            (Field::Speaker, &s.voice),
            (Field::Speed, &speed),
            (Field::Test, "Play sample"),
            (Field::Background, on(s.background)),
            (Field::StopService, "All windows"),
            (Field::PreloadStt, s.preload_stt.map_or("Auto", on)),
            (Field::PreloadTts, s.preload_tts.map_or("Auto", on)),
            (
                Field::Idle,
                if s.keep_resident { "Disabled" } else { &idle },
            ),
            (Field::Resident, on(s.keep_resident)),
            #[cfg(target_os = "macos")]
            (Field::Login, on(s.start_at_login)),
            (Field::Save, ""),
        ]
        .into_iter()
        .map(|(field, value)| (field, format!("{:<26} {value}", field.title())))
        .filter(|(_, label)| label.to_lowercase().contains(&query))
        .collect()
    }

    pub(super) fn choices(&self, field: Field, filter: &str) -> Vec<(String, String)> {
        let s = &self.settings;
        let mut options = match field {
            Field::Onset
            | Field::Prepare
            | Field::Endpoint
            | Field::Cap
            | Field::Sentence
            | Field::Paragraph => {
                let values: &[u32] = match field {
                    Field::Onset => &[30, 60, 90, 120, 180, 250],
                    Field::Prepare => &[0, 100, 150, 200, 240, 300, 400],
                    Field::Endpoint => &[250, 350, 480, 600, 750, 1000, 1500, 2000],
                    Field::Cap => &[5, 10, 15, 20, 24, 30, 60, 120],
                    _ => &[0, 100, 150, 200, 250, 350, 500, 750, 1000, 1500, 2000],
                };
                let mut choices = Vec::new();
                if field == Field::Sentence {
                    choices.push("Natural".to_owned());
                }
                if field == Field::Paragraph {
                    choices.push("Inherit".to_owned());
                }
                choices.extend(
                    values
                        .iter()
                        .filter(|&&v| self.valid_timing(field, v))
                        .map(u32::to_string),
                );
                if let Ok(n) = filter.trim().parse::<u32>() {
                    return if self.valid_timing(field, n) {
                        vec![(n.to_string(), format!("  {n}"))]
                    } else {
                        vec![]
                    };
                }
                choices
            }
            Field::Stt => vec!["nano".to_owned(), "auto".to_owned()],
            Field::Tts | Field::Language => vec!["auto".to_owned()],
            Field::Speaker => self.speakers.clone(),
            Field::Idle => [1, 5, 15, 30, 60, 120].map(|n| n.to_string()).to_vec(),
            Field::Speed => (5..=20).map(|n| (n as f32 / 10.).to_string()).collect(),
            Field::Key => ["ctrl-v", "space", "right-alt"].map(str::to_owned).to_vec(),
            _ => return vec![],
        };
        let current = match field {
            Field::Stt => {
                options.extend(self.stt_models.clone());
                s.recognizer().to_owned()
            }
            Field::Tts => {
                options.extend(self.tts_models.clone());
                s.synthesizer().to_owned()
            }
            Field::Language => {
                options.extend(self.languages.clone());
                s.language.clone()
            }
            Field::Key => match s.key {
                VoiceKey::CtrlV => "ctrl-v",
                VoiceKey::Space => "space",
                VoiceKey::RightAlt => "right-alt",
            }
            .into(),
            field if field.is_timing() => self.timing_value(field),
            Field::Speaker => s.voice.clone(),
            Field::Idle => s.idle_minutes.to_string(),
            _ => s.speed.to_string(),
        };
        if !options.contains(&current) {
            options.push(current.clone());
        }
        let query = filter.trim().to_lowercase();
        options
            .into_iter()
            .filter_map(|value| {
                let label = match (field, value.as_str()) {
                    (Field::Stt, "nano") => "Prefer Nano · fall back to automatic".into(),
                    (Field::Stt | Field::Tts, "auto") => "Automatic · best installed".into(),
                    (Field::Key, "right-alt") => {
                        "Right Alt / Option · Kitty keyboard protocol".into()
                    }
                    (Field::Key, "space") => "Space · tap empty or hold".into(),
                    (Field::Key, "ctrl-v") => "Ctrl+V".into(),
                    (Field::Idle, _) => format!("{value} min"),
                    (Field::Speed, _) => format!("{value}×"),
                    _ => value.clone(),
                };
                let selected = if current == value { "✓" } else { " " };
                (label.to_lowercase().contains(&query) || value.to_lowercase().contains(&query))
                    .then(|| (value, format!("{selected} {label}")))
            })
            .collect()
    }
}

impl Model {
    pub(super) fn set_background(&mut self, enabled: bool) -> Vec<Command> {
        let commands = if enabled {
            vec![Command::StartVoiceService]
        } else {
            self.stop_voice_service()
        };
        self.voice.settings.background = enabled;
        self.voice.settings.start_at_login &= enabled;
        self.voice.details = Default::default();
        self.status_line = if enabled {
            "Background voice enabled"
        } else {
            "In-process voice enabled"
        }
        .into();
        commands
    }

    pub(super) fn voice_page(&mut self, page: PalettePage, selected: usize) {
        self.palette_open = true;
        self.palette_page = page;
        self.palette_query.clear();
        self.palette_state = ListState::default().with_selected(Some(selected));
    }

    pub(super) fn voice_menu_action(&mut self, index: usize) -> Vec<Command> {
        let Some((field, _)) = self
            .voice
            .rows(
                &self.palette_query,
                matches!(self.palette_page, PalettePage::VoiceTiming),
            )
            .get(index)
            .cloned()
        else {
            return vec![];
        };
        let s = &mut self.voice.settings;
        match field {
            Field::Clean => s.clean = !s.clean,
            Field::Pauses => s.detect_pauses = !s.detect_pauses,
            Field::Timing => self.voice_page(PalettePage::VoiceTiming, 0),
            Field::Breaks => s.ssml_breaks = !s.ssml_breaks,
            Field::Polish => s.polish = !s.polish,
            Field::Send => {
                s.send = !s.send;
                self.voice.auto_send &= s.send;
            }
            Field::Think => return self.set_think_aloud(!self.voice.settings.think_aloud),
            Field::Speak => {
                s.tts = !s.tts;
                if s.tts {
                    return self.load_voice(true);
                }
                return self.stop_speaking();
            }
            Field::Test => {
                if matches!(
                    self.voice.phase,
                    super::Phase::Idle | super::Phase::Speaking | super::Phase::Narrating
                ) {
                    self.palette_open = false;
                    self.palette_query.clear();
                    self.voice.preview.clear();
                    self.voice.phase = super::Phase::Speaking;
                    return vec![Command::SpeakProgress(
                        super::voice::speaker_sample(s).into(),
                    )];
                }
            }
            Field::Background => return self.set_background(!self.voice.settings.background),
            Field::StopService => {
                self.palette_open = false;
                self.palette_query.clear();
                return self.stop_voice_service();
            }
            Field::PreloadStt | Field::PreloadTts => {
                let choice = if field == Field::PreloadStt {
                    &mut s.preload_stt
                } else {
                    &mut s.preload_tts
                };
                *choice = match *choice {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
            }
            Field::Resident => s.keep_resident = !s.keep_resident,
            #[cfg(target_os = "macos")]
            Field::Login => {
                s.start_at_login = !s.start_at_login;
                if s.start_at_login && !s.background {
                    return self.set_background(true);
                }
            }
            Field::Save => {
                self.palette_open = false;
                self.palette_query.clear();
                return vec![Command::SaveVoice];
            }
            _ => self.voice_page(PalettePage::VoicePick(field, false), 0),
        }
        vec![]
    }

    pub(super) fn back_from_voice_choice(&mut self, field: Field, from_models: bool) {
        let index = self
            .voice
            .rows("", field.is_timing())
            .iter()
            .position(|(f, _)| *f == field)
            .unwrap_or_default();
        if from_models {
            self.palette_query.clear();
            let role = self
                .role_choices()
                .iter()
                .position(|(page, _)| matches!(page, PalettePage::VoicePick(f, _) if *f == field))
                .unwrap_or_default();
            self.voice_page(PalettePage::Roles, role);
        } else {
            self.voice_page(
                if field.is_timing() {
                    PalettePage::VoiceTiming
                } else {
                    PalettePage::Voice
                },
                index,
            );
        }
    }

    pub(super) fn choose_voice(
        &mut self,
        field: Field,
        from_models: bool,
        index: usize,
    ) -> Vec<Command> {
        let Some((value, _)) = self
            .voice
            .choices(field, &self.palette_query)
            .into_iter()
            .nth(index)
        else {
            return vec![];
        };
        let s = &mut self.voice.settings;
        match field {
            Field::Key => {
                s.key = match value.as_str() {
                    "space" => VoiceKey::Space,
                    "right-alt" => VoiceKey::RightAlt,
                    _ => VoiceKey::CtrlV,
                }
            }
            Field::Onset => s.speech_onset_ms = value.parse().unwrap_or(s.speech_onset_ms),
            Field::Prepare => s.prepare_after_ms = value.parse().unwrap_or(s.prepare_after_ms),
            Field::Endpoint => s.endpoint_ms = value.parse().unwrap_or(s.endpoint_ms),
            Field::Cap => {
                s.max_utterance_seconds = value.parse().unwrap_or(s.max_utterance_seconds);
            }
            Field::Sentence => s.sentence_pause_ms = value.parse().ok(),
            Field::Paragraph => s.paragraph_pause_ms = value.parse().ok(),
            Field::Speaker => s.voice = value,
            Field::Language => s.language = value,
            Field::Idle => {
                if let Ok(minutes) = value.parse() {
                    s.idle_minutes = minutes;
                    s.keep_resident = false;
                }
            }
            Field::Speed => {
                if let Ok(n) = value.parse() {
                    s.speed = n;
                }
            }
            Field::Stt => {
                s.fast_stt = value == "nano";
                s.stt_model = (!matches!(value.as_str(), "nano" | "auto")).then_some(value);
            }
            Field::Tts => s.tts_model = (value != "auto").then_some(value),
            _ => return vec![],
        }
        self.back_from_voice_choice(field, from_models);
        if matches!(field, Field::Stt | Field::Tts) {
            self.load_voice(field == Field::Tts)
        } else {
            vec![]
        }
    }

    pub(super) fn load_voice(&mut self, tts: bool) -> Vec<Command> {
        let i = usize::from(tts);
        self.voice.loading[i] = true;
        self.voice.details[i].clear();
        if tts {
            self.voice.speakers.clear();
        } else {
            self.voice.languages.clear();
        }
        vec![Command::LoadVoice(tts)]
    }
}
