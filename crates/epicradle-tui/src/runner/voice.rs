//! One active audio operation per TUI. Dropping it disconnects capture,
//! cancels pending inference and kills the audio player.
use crate::app::{Message, voice::Settings};
use epicradle_runtime::KernelService;
use epicradle_types::SessionId;
use std::{
    pin::Pin,
    sync::{Arc, mpsc},
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Shortcuts {
    right_alt_down: bool,
    space: Option<SpacePress>,
}

enum SpacePress {
    Blank,
    Typed(crate::app::voice::SpaceAnchor),
    Held,
}

impl Shortcuts {
    pub fn input(&mut self, event: &super::Event, model: &super::Model, msgs: &mut Vec<Message>) {
        use super::{Event, KeyCode, KeyEvent, KeyEventKind};
        use crate::app::voice::{Phase, VoiceKey};
        if let Event::Key(KeyEvent {
            code: KeyCode::Char(' '),
            kind,
            modifiers,
            ..
        }) = event
            && model.voice.settings.key == VoiceKey::Space
            && (modifiers.is_empty() || *kind == KeyEventKind::Release)
        {
            self.right_alt_down = false;
            match kind {
                KeyEventKind::Press => {
                    self.space = match model.voice.phase {
                        Phase::Recording | Phase::Processing => None,
                        _ if model.space_dictates() => Some(SpacePress::Blank),
                        _ => model.space_anchor(false).map(SpacePress::Typed),
                    };
                    msgs.push(Message::InputChar(' '));
                }
                KeyEventKind::Repeat => {
                    match self.space.take() {
                        Some(SpacePress::Blank) if model.voice.phase == Phase::Recording => {}
                        Some(SpacePress::Typed(anchor))
                            if model.space_anchor(true).as_ref() == Some(&anchor)
                                && !matches!(
                                    model.voice.phase,
                                    Phase::Recording | Phase::Processing
                                ) =>
                        {
                            // Legacy terminals send only presses. Keep normal typing immediate,
                            // then undo just the provisional space once we know this is a hold.
                            msgs.extend([Message::InputBackspace, Message::Dictate]);
                        }
                        Some(SpacePress::Held) => {}
                        _ => return,
                    }
                    self.space = Some(SpacePress::Held);
                }
                KeyEventKind::Release => {
                    if matches!(self.space.take(), Some(SpacePress::Held))
                        && model.voice.phase == Phase::Recording
                    {
                        msgs.push(Message::Dictate);
                    }
                }
            }
            return;
        }
        if matches!(
            event,
            Event::FocusOut
                | Event::Paste(_)
                | Event::Key(KeyEvent {
                    kind: KeyEventKind::Press,
                    ..
                })
        ) && !(matches!(self.space, Some(SpacePress::Held))
            && model.voice.phase == Phase::Recording
            && !matches!(event, Event::FocusOut))
        {
            self.space = None;
        }
        // Repeated keys must never select an approval action.
        if model.pending_approval.is_some()
            && matches!(
                event,
                Event::Key(KeyEvent {
                    kind: KeyEventKind::Repeat,
                    ..
                })
            )
        {
            return;
        }
        msgs.extend(self.map(event, model));
    }

    pub fn map(&mut self, event: &super::Event, model: &super::Model) -> Option<Message> {
        use super::{Event, KeyCode, KeyEvent, KeyEventKind, Modifiers};
        use crate::app::voice::VoiceKey;
        use ratatui_termina::termina::event::ModifierKeyCode;
        match event {
            Event::Key(KeyEvent {
                code: KeyCode::Modifier(ModifierKeyCode::RightAlt),
                kind,
                modifiers,
                ..
            }) if model.voice.settings.key == VoiceKey::RightAlt => {
                // Only a solo tap counts. Option+letter and other chords cancel the tap.
                match kind {
                    KeyEventKind::Press => {
                        self.right_alt_down = (*modifiers - Modifiers::ALT).is_empty();
                    }
                    KeyEventKind::Release => {
                        return std::mem::take(&mut self.right_alt_down)
                            .then_some(Message::Dictate);
                    }
                    KeyEventKind::Repeat => {}
                }
                return None;
            }
            Event::Key(_) | Event::FocusOut | Event::Paste(_) | Event::Mouse(_) => {
                self.right_alt_down = false;
            }
            _ => {}
        }
        super::map_terminal_event(event, model.mode)
    }
}

// Only the Epichord backend consumes the text payloads.
#[cfg_attr(not(all(feature = "local-voice", unix)), allow(dead_code))]
pub(super) enum Speech {
    Summary(String),
    Progress(String),
}

type Output = Result<Option<(String, bool)>, String>;

#[derive(Default)]
pub(super) struct Audio {
    stop: Option<mpsc::Sender<()>>,
    skip_polish: CancellationToken,
    job: Option<Pin<Box<dyn Future<Output = Output> + Send>>>,
    #[cfg(all(feature = "local-voice", unix))]
    engines: local::Engines,
    updates: Option<tokio::sync::mpsc::UnboundedReceiver<Message>>,
}

pub(super) fn discover() -> (Vec<String>, Vec<String>) {
    #[cfg(all(feature = "local-voice", unix))]
    {
        let mut stt = std::collections::BTreeSet::new();
        let mut tts = std::collections::BTreeSet::new();
        for model in epichord::hub::Search::new().discover() {
            if model.path.join("onnx").is_dir() != epichord::HAS_ONNX {
                continue;
            }
            let list = match model.architecture.task() {
                epichord::Task::SpeechToText => &mut stt,
                epichord::Task::TextToSpeech => &mut tts,
                _ => continue,
            };
            list.insert(
                model
                    .repo
                    .unwrap_or_else(|| model.path.display().to_string()),
            );
        }
        (stt.into_iter().collect(), tts.into_iter().collect())
    }
    #[cfg(not(all(feature = "local-voice", unix)))]
    (vec![], vec![])
}

impl Audio {
    #[cfg(all(feature = "local-voice", unix))]
    pub fn configure(
        &mut self,
        s: &Settings,
        path: Option<&std::path::Path>,
        tx: &tokio::sync::mpsc::Sender<super::AsyncMsg>,
    ) {
        if let Some(client) = self.engines.configure(s, path) {
            let tx = tx.clone();
            tokio::spawn(async move {
                if let Err(e) = client.start().await {
                    let _ = tx
                        .send(super::AsyncMsg::Global(Message::SystemNotice(e)))
                        .await;
                }
            });
        }
    }

    #[cfg(all(feature = "local-voice", unix))]
    pub fn stop_service(
        &self,
        path: Option<&std::path::Path>,
        tx: tokio::sync::mpsc::Sender<super::AsyncMsg>,
    ) {
        let client = self.engines.controller(path);
        tokio::spawn(async move {
            let notice = client.stop().await.unwrap_or_else(|e| e);
            let _ = tx
                .send(super::AsyncMsg::Global(Message::SystemNotice(notice)))
                .await;
        });
    }

    // Only the optional backend needs to select an engine on this instance.
    #[cfg_attr(
        not(all(feature = "local-voice", unix)),
        allow(clippy::unused_self, clippy::needless_pass_by_ref_mut)
    )]
    pub fn load(
        &mut self,
        tts: bool,
        model: &mut super::Model,
        tx: tokio::sync::mpsc::Sender<super::AsyncMsg>,
    ) {
        let settings = &model.voice.settings;
        let selection = if tts {
            settings.synthesizer()
        } else {
            settings.recognizer()
        }
        .to_owned();
        model.voice.loading[usize::from(tts)] = true;
        #[cfg(all(feature = "local-voice", unix))]
        let engines = self.engines.select(tts, &selection);
        tokio::spawn(async move {
            #[cfg(all(feature = "local-voice", unix))]
            let result = engines.prepare(tts).await;
            #[cfg(not(all(feature = "local-voice", unix)))]
            let result = Err("Local speech requires a epiCradle build with Epichord".into());
            let _ = tx
                .send(super::AsyncMsg::Global(Message::VoiceLoaded(
                    tts, selection, result,
                )))
                .await;
        });
    }

    pub fn cancel(&mut self) {
        self.stop = None;
        self.job = None;
        self.updates = None;
    }

    pub fn finish(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    pub async fn next(&mut self, polish: bool) -> Message {
        // An opt-out while recording or transcribing also applies to this clip.
        if !polish {
            self.skip_polish.cancel();
        }
        let Some(job) = &mut self.job else {
            return std::future::pending().await;
        };
        // The job stays pinned across UI redraws. Dropping the receiver on
        // cancellation also prevents stale previews from reaching a new chat.
        let result = if let Some(updates) = &mut self.updates {
            tokio::select! {
                result = job => result,
                Some(update) = updates.recv() => return update,
            }
        } else {
            job.await
        };
        self.cancel();
        Message::VoiceResult(result)
    }

    #[cfg(all(feature = "local-voice", unix))]
    pub fn start(
        &mut self,
        kernel: Arc<dyn KernelService>,
        id: SessionId,
        settings: Settings,
        answer: Option<Speech>,
    ) {
        self.cancel();
        let engines = if answer.is_some() {
            self.engines.select(true, settings.synthesizer())
        } else {
            self.engines.select(false, settings.recognizer())
        };
        let (updates, messages) = tokio::sync::mpsc::unbounded_channel();
        self.updates = Some(messages);
        if let Some(speech) = answer {
            self.job = Some(Box::pin(local::speak(
                engines, kernel, id, settings, speech, updates,
            )));
        } else {
            let (tx, rx) = mpsc::channel();
            self.skip_polish = CancellationToken::new();
            self.stop = Some(tx);
            self.job = Some(Box::pin(local::dictate(
                engines,
                kernel,
                id,
                settings,
                rx,
                self.skip_polish.clone(),
                updates,
            )));
        }
    }

    #[cfg(not(all(feature = "local-voice", unix)))]
    pub fn start(
        &mut self,
        _: Arc<dyn KernelService>,
        _: SessionId,
        _: Settings,
        _: Option<Speech>,
    ) {
        self.job = Some(Box::pin(async {
            Err("Local speech requires a epiCradle build with Epichord".into())
        }));
    }
}

#[cfg(all(feature = "local-voice", unix))]
pub mod local {
    pub mod service;
    use super::{Arc, KernelService, Output, SessionId, Settings, mpsc};
    use crate::app::Message;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use epichord::prelude::{Engine, Pending, SpeakOptions, TranscribeOptions, Transcript};
    use epicradle_runtime::VoiceTask;
    use std::{
        sync::Mutex,
        time::{Duration, Instant},
    };
    use tokio::sync::{OnceCell, mpsc::UnboundedSender};
    use tokio::task::spawn_blocking;

    const _: () = assert!(
        epichord::HAS_MLX || epichord::HAS_ONNX,
        "Select voice-mlx or voice-metal on Apple silicon, or voice-onnx or voice-cuda for ONNX Runtime"
    );

    type Cache = Arc<OnceCell<Engine>>;

    #[derive(Default, Clone)]
    pub(super) struct Engines {
        slots: [(String, Cache); 2],
        client: Option<service::Client>,
    }

    impl Engines {
        pub(super) fn controller(&self, path: Option<&std::path::Path>) -> service::Client {
            self.client.clone().unwrap_or_else(|| {
                let root = path.and_then(std::path::Path::parent).map_or_else(
                    || {
                        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                            .join(".epicradle")
                    },
                    std::path::Path::to_owned,
                );
                service::Client::new(root)
            })
        }

        pub(super) fn configure(
            &mut self,
            s: &Settings,
            path: Option<&std::path::Path>,
        ) -> Option<service::Client> {
            if s.background == self.client.is_some() {
                return self.client.clone();
            }
            let old = std::mem::take(self);
            spawn_blocking(move || drop(old));
            if s.background {
                self.client = Some(self.controller(path));
            }
            self.client.clone()
        }

        pub(super) fn select(&mut self, tts: bool, selection: &str) -> Self {
            let slot = &mut self.slots[usize::from(tts)];
            if slot.0 != selection {
                let old = std::mem::replace(slot, (selection.to_owned(), Cache::default()));
                // Dropping an engine can wait for ongoing warm-up.
                spawn_blocking(move || drop(old));
            }
            self.clone()
        }

        pub(super) async fn prepare(&self, tts: bool) -> Result<(String, Vec<String>), String> {
            if let Some(client) = &self.client {
                return client
                    .prepare(tts, self.slots[usize::from(tts)].0.clone())
                    .await;
            }
            self.prepare_local(tts).await
        }

        async fn prepare_local(&self, tts: bool) -> Result<(String, Vec<String>), String> {
            let engine = self.open(tts).await?;
            engine.warm_up();
            if let Some(info) = engine.text_to_speech_info() {
                Ok((
                    info.model.clone(),
                    info.voices.iter().map(|v| v.id.clone()).collect(),
                ))
            } else {
                let info = engine.speech_to_text_info().ok_or("No recognizer")?;
                Ok((info.model.clone(), info.languages.clone()))
            }
        }

        async fn open(&self, tts: bool) -> Result<Engine, String> {
            let (selection, cache) = &self.slots[usize::from(tts)];
            let selection = selection.clone();
            cached(cache, move || {
                if tts {
                    let builder = Engine::builder().no_speech_to_text();
                    return if selection == "auto" {
                        builder
                    } else {
                        builder.text_to_speech(selection)
                    }
                    .build();
                }
                let builder = || Engine::builder().no_text_to_speech();
                if selection == "nano" {
                    for repo in epichord::hub::supported_models()
                        .into_iter()
                        .filter(|m| {
                            m.task == epichord::Task::SpeechToText.name()
                                && m.repo.contains("-nano")
                        })
                        .map(|m| m.repo)
                    {
                        match builder().speech_to_text(repo).build() {
                            Err(
                                epichord::Error::ModelNotFound { .. }
                                | epichord::Error::MissingFile { .. },
                            ) => {}
                            result => return result,
                        }
                    }
                }
                if selection == "auto" || selection == "nano" {
                    builder().build()
                } else {
                    builder().speech_to_text(selection).build()
                }
            })
            .await
        }
    }

    async fn cached(
        cache: &Cache,
        build: impl FnOnce() -> epichord::Result<Engine> + Send + 'static,
    ) -> Result<Engine, String> {
        cache
            .get_or_try_init(|| async {
                spawn_blocking(build)
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            })
            .await
            .cloned()
    }

    // The recording thread sends mono blocks every 60 ms. The two-minute
    // capture limit bounds buffered audio even while the model loads.
    type Blocks = UnboundedSender<(u32, Vec<f32>)>;

    fn record(stop: &mpsc::Receiver<()>, blocks: &Blocks) -> Result<(), String> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("No default microphone")?;
        let input = device.default_input_config().map_err(|e| e.to_string())?;
        match input.sample_format() {
            cpal::SampleFormat::F32 => capture::<f32>(&device, input.config(), stop, blocks),
            cpal::SampleFormat::I16 => capture::<i16>(&device, input.config(), stop, blocks),
            format => Err(format!("Unsupported microphone format {format}")),
        }
    }

    fn capture<T: cpal::SizedSample>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        stop: &mpsc::Receiver<()>,
        blocks: &Blocks,
    ) -> Result<(), String>
    where
        f32: cpal::FromSample<T>,
    {
        let rate = config.sample_rate;
        let channels = usize::from(config.channels);
        let limit = rate as usize * 120;
        let allocate = || Vec::with_capacity(rate as usize / 4);
        let samples = Arc::new(Mutex::new(allocate()));
        let buffer = samples.clone();
        let (errors, failure) = mpsc::channel();
        let mut remaining = limit;
        let stream = device
            .build_input_stream(
                config,
                move |data: &[T], _| {
                    let mut out = buffer.lock().unwrap();
                    let count = (data.len() / channels).min(remaining);
                    remaining -= count;
                    out.extend(data.chunks_exact(channels).take(count).map(|frame| {
                        frame.iter().map(|x| x.to_sample::<f32>()).sum::<f32>() / channels as f32
                    }));
                },
                move |err| {
                    let _ = errors.send(err);
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        let started = Instant::now();
        let mut stream = Some(stream);
        let mut audible = false;
        loop {
            let done = match stop.recv_timeout(Duration::from_millis(60)) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Cancelled".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    started.elapsed() >= Duration::from_secs(120)
                }
            };
            if let Ok(err) = failure.try_recv() {
                return Err(err.to_string());
            }
            if done {
                drop(stream.take());
            }
            let next = allocate();
            let block = std::mem::replace(&mut *samples.lock().unwrap(), next);
            audible |= block.iter().any(|v| v.abs() >= 0.0001);
            if !block.is_empty() {
                blocks.send((rate, block)).map_err(|_| "Cancelled")?;
            }
            if done {
                break;
            }
        }
        if !audible {
            return Err(
                "No audio detected. Check microphone permissions for your terminal.".into(),
            );
        }
        Ok(())
    }

    async fn listen(
        mut session: epichord::Transcription,
        input: &mut tokio::sync::mpsc::UnboundedReceiver<(u32, Vec<f32>)>,
        updates: &UnboundedSender<Message>,
    ) -> epichord::Transcription {
        let mut preview: Option<Pending<Transcript>> = None;
        let mut next_preview = 0.4;
        loop {
            // Keep taking audio during recognition. Closing the microphone
            // drops the speculative request so finish() never waits on it.
            let block = if let Some(pending) = &mut preview {
                tokio::select! {
                    biased;
                    chunk = input.recv() => chunk,
                    result = pending => {
                        preview = None;
                        if let Ok(partial) = result && !partial.text.trim().is_empty() {
                            let _ = updates.send(Message::VoicePreview(partial.text));
                        }
                        continue;
                    }
                }
            } else {
                input.recv().await
            };
            let Some((rate, samples)) = block else {
                return session;
            };
            if session.is_empty() {
                session = session.sample_rate(rate);
            }
            session.push(&samples);
            // Skip backlogged audio while a cold model is loading.
            if preview.is_none()
                && session.duration() >= next_preview
                && input.is_empty()
                && !input.is_closed()
            {
                preview = Some(session.preview());
                next_preview = session.duration() + 0.32;
            }
        }
    }

    // Automatic endpoints only split recognition work. The operator still
    // controls when the complete recording is polished or sent.
    async fn listen_pauses(
        engine: &Engine,
        options: TranscribeOptions,
        settings: &Settings,
        input: &mut tokio::sync::mpsc::UnboundedReceiver<(u32, Vec<f32>)>,
        updates: &UnboundedSender<Message>,
    ) -> Result<String, String> {
        let Some((rate, first)) = input.recv().await else {
            return Ok(String::new());
        };
        let timing = epichord::LiveOptions::new()
            .speech_onset_ms(settings.speech_onset_ms)
            .prepare_after_ms(settings.prepare_after_ms)
            .endpoint_ms(settings.endpoint_ms)
            .max_utterance_seconds(settings.max_utterance_seconds);
        let mut live = engine
            .live_transcription_with(rate, options, timing)
            .map_err(|e| e.to_string())?;
        let mut finished = String::new();
        let mut drain = |live: &mut epichord::LiveTranscription| -> Result<(), String> {
            while let Some(result) = live.poll() {
                let part = result.map_err(|e| e.to_string())?;
                let words = part.text.trim();
                if words.is_empty() {
                    continue;
                }
                let mut text = finished.clone();
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(words);
                if !part.preview {
                    finished.clone_from(&text);
                }
                let _ = updates.send(Message::VoicePreview(text));
            }
            Ok(())
        };
        let mut block = Some(first);
        while let Some(samples) = block {
            for chunk in samples.chunks(live.block_samples()) {
                loop {
                    drain(&mut live)?;
                    match live.push(chunk, false) {
                        Ok(()) => break,
                        Err(epichord::Error::Busy) => {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                }
                drain(&mut live)?;
            }
            block = input.recv().await.map(|(_, samples)| samples);
        }
        loop {
            drain(&mut live)?;
            match live.flush() {
                Ok(()) => break,
                Err(epichord::Error::Busy) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(e) => return Err(e.to_string()),
            }
        }
        while live.pending_finals() > 0 {
            drain(&mut live)?;
            if live.pending_finals() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(finished)
    }

    async fn recognize(
        engines: &Engines,
        settings: &Settings,
        input: &mut tokio::sync::mpsc::UnboundedReceiver<(u32, Vec<f32>)>,
        updates: &UnboundedSender<Message>,
    ) -> Result<String, String> {
        let engine = engines.open(false).await?;
        if let Some(info) = engine.speech_to_text_info() {
            let _ = updates.send(Message::VoiceEngine(format!(
                "Last recognizer · {} · {}",
                if epichord::HAS_ONNX {
                    "ONNX Runtime"
                } else {
                    "MLX"
                },
                info.model
            )));
        }
        let mut options = TranscribeOptions::new();
        if settings.clean {
            options = options.clean();
        }
        if settings.language != "auto" {
            options = options.language(settings.language.clone());
        }
        let text = if settings.detect_pauses {
            listen_pauses(&engine, options, settings, input, updates).await?
        } else {
            let mut session = listen(engine.transcription(options), input, updates).await;
            session.finish().await.map_err(|e| e.to_string())?.text
        };
        Ok(text)
    }

    pub(super) async fn dictate(
        engines: Engines,
        kernel: Arc<dyn KernelService>,
        id: SessionId,
        settings: Settings,
        stop: mpsc::Receiver<()>,
        skip_polish: super::CancellationToken,
        updates: UnboundedSender<Message>,
    ) -> Output {
        let (blocks, mut input) = tokio::sync::mpsc::unbounded_channel();
        let recording = spawn_blocking(move || record(&stop, &blocks));
        let result = if let Some(client) = &engines.client {
            client.listen(&settings, &mut input, &updates).await
        } else {
            recognize(&engines, &settings, &mut input, &updates).await
        };
        drop(input);
        let text = result?;
        recording.await.map_err(|e| e.to_string())??;
        if text.trim().is_empty() {
            return Err("No speech detected".into());
        }
        if !settings.polish || skip_polish.is_cancelled() {
            return Ok(Some((text, false)));
        }
        let _ = updates.send(Message::VoicePolishing(text.clone()));
        tokio::select! {
            biased;
            () = skip_polish.cancelled() => Ok(Some((text,false))),
            result = kernel.voice_text(id, VoiceTask::Polish, text.clone()) => match result {
                Some(edited) => Ok(Some((edited,false))),
                None => Ok(Some((text,true))),
            }
        }
    }

    pub(super) async fn speak(
        engines: Engines,
        kernel: Arc<dyn KernelService>,
        id: SessionId,
        settings: Settings,
        speech: super::Speech,
        updates: UnboundedSender<Message>,
    ) -> Output {
        let summary = match speech {
            super::Speech::Progress(text) => text,
            super::Speech::Summary(text) => {
                // Avoid another provider round trip for an already short reply.
                if text.len() > 65536 || epicradle_policy::SecretRedactor::redact(&text).count > 0 {
                    return Ok(None);
                }
                let excerpt = spoken_excerpt(&text);
                let summary = if text.trim().chars().count() <= 220
                    && !text.trim().contains('\n')
                    && excerpt.is_some()
                {
                    excerpt
                } else {
                    tokio::time::timeout(
                        Duration::from_secs(8),
                        kernel.voice_text(id, VoiceTask::Brief, text),
                    )
                    .await
                    .ok()
                    .flatten()
                    .filter(|t| !t.trim().is_empty())
                    .or(excerpt)
                };
                let Some(summary) = summary else {
                    return Ok(None);
                };
                summary
            }
        };
        let _ = updates.send(Message::VoicePreview(summary.clone()));
        output(&engines, &settings, &summary).await?;
        Ok(None)
    }

    fn spoken_excerpt(text: &str) -> Option<String> {
        let mut code = false;
        let line = text.lines().map(str::trim).find(|s| {
            if s.starts_with("```") || s.starts_with("~~~") {
                code = !code;
                return false;
            }
            !code && !s.is_empty() && !s.starts_with('|') && !s.contains("://")
        })?;
        let plain = line
            .trim_start_matches(['#', '-', '>', ' '])
            .replace(['*', '`'], "");
        let excerpt = plain.chars().take(320).collect::<String>();
        (!excerpt.trim().is_empty()).then_some(excerpt)
    }

    async fn synthesize(
        engines: &Engines,
        s: &Settings,
        text: &str,
    ) -> Result<epichord::SpeechStream, String> {
        let engine = engines.open(true).await?;
        let mut options = SpeakOptions::new()
            .voice(s.voice.clone())
            .speed(s.speed)
            .max_buffered_phrases(2)
            .ssml_breaks(s.ssml_breaks);
        options.sentence_pause_ms = s.sentence_pause_ms;
        options.paragraph_pause_ms = s.paragraph_pause_ms;
        engine
            .try_speak_stream(text, options)
            .map_err(|e| e.to_string())
    }

    async fn output(engines: &Engines, s: &Settings, text: &str) -> Result<(), String> {
        if let Some(client) = &engines.client {
            return client.say(s, text).await;
        }
        let mut stream = synthesize(engines, s, text).await?;
        let mut playback = Playback::new(s);
        while let Some(clip) = stream.next_async().await.map_err(|e| e.to_string())? {
            playback.push(clip).await?;
        }
        playback.finish().await
    }

    // Starting a player adds a launch gap between files. Preserve sample-level boundaries
    // for timed summaries, while still streaming ordinary replies phrase by phrase.
    struct Playback {
        timed: bool,
        pending: Option<epichord::Samples>,
        played: bool,
    }

    impl Playback {
        fn new(s: &Settings) -> Self {
            Self {
                timed: s.sentence_pause_ms.is_some()
                    || s.paragraph_pause_ms.is_some()
                    || s.ssml_breaks,
                pending: None,
                played: false,
            }
        }
        async fn push(&mut self, clip: epichord::Samples) -> Result<(), String> {
            if self.timed {
                if let Some(pending) = &mut self.pending {
                    pending.append(&clip);
                } else {
                    self.pending = Some(clip);
                }
                // Bound memory even for a reply with many long explicit pauses.
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|audio| audio.duration() >= 90.)
                    && let Some(audio) = self.pending.take()
                {
                    play(audio).await?;
                    self.played = true;
                }
            } else {
                play(clip).await?;
                self.played = true;
            }
            Ok(())
        }
        async fn finish(self) -> Result<(), String> {
            match self.pending {
                Some(audio) => play(audio).await,
                None if self.played => Ok(()),
                None => Err("Speech model returned no audio".into()),
            }
        }
    }

    async fn play(clip: epichord::Samples) -> Result<(), String> {
        if !clip.level().is_finite() || clip.level() < 0.00001 {
            return Err("Speech model returned silent or invalid audio".into());
        }
        let file = spawn_blocking(move || {
            let file = tempfile::Builder::new()
                .suffix(".wav")
                .tempfile()
                .map_err(|e| e.to_string())?;
            clip.write_wav(file.path()).map_err(|e| e.to_string())?;
            Ok::<_, String>(file)
        })
        .await
        .map_err(|e| e.to_string())??;
        #[cfg(target_os = "macos")]
        let player = "/usr/bin/afplay";
        #[cfg(not(target_os = "macos"))]
        let player = "/usr/bin/aplay";
        let status = epicradle_types::process::command(player)
            .arg(file.path())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|e| format!("Cannot start {player}: {e}"))?;
        if !status.success() {
            return Err(format!("Playback failed ({status})"));
        }
        Ok(())
    }
    #[tokio::test]
    async fn preview_arrives_before_stop_and_final_covers_every_block() {
        use epichord::backend::{SpeechToText, SttRequest};
        struct Counter;
        impl SpeechToText for Counter {
            fn transcribe(
                &mut self,
                request: &SttRequest,
                _: &epichord::CancelToken,
            ) -> epichord::Result<Transcript> {
                Ok(Transcript::new(format!("{} frames", request.audio.len())))
            }
        }
        let info = epichord::SpeechToTextInfo::custom("counter", 30.0);
        let engine = Engine::custom()
            .speech_to_text(info, || Counter)
            .build()
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (updates, mut messages) = tokio::sync::mpsc::unbounded_channel();
        let session = engine.transcription(TranscribeOptions::new());
        let microphone = async move {
            tx.send((48000, vec![0.1; 24000])).unwrap();
            let message = tokio::time::timeout(Duration::from_secs(3), messages.recv())
                .await
                .unwrap();
            assert_eq!(message, Some(Message::VoicePreview("24000 frames".into())));
            tx.send((48000, vec![0.2; 12000])).unwrap();
        };
        let (mut session, ()) = tokio::join!(listen(session, &mut rx, &updates), microphone);
        assert_eq!(session.finish().await.unwrap().text, "36000 frames");
    }
    #[tokio::test]
    async fn pauses_commit_segments_without_sending_and_flush_an_active_tail() {
        struct Recognizer;
        impl epichord::backend::SpeechToText for Recognizer {
            fn transcribe(
                &mut self,
                request: &epichord::backend::SttRequest,
                _: &epichord::CancelToken,
            ) -> epichord::Result<Transcript> {
                Ok(Transcript::new(
                    if request.audio.values.iter().any(|x| *x > 0.5) {
                        "second"
                    } else {
                        "first"
                    }
                    .into(),
                ))
            }
        }
        let engine = Engine::custom()
            .speech_to_text(epichord::SpeechToTextInfo::custom("fixture", 30.0), || {
                Recognizer
            })
            .build()
            .unwrap();
        // A custom 750 ms endpoint must keep this 600 ms pause inside one segment.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        for (value, len) in [(0.2, 3200), (0.0, 9600), (0.8, 3200)] {
            tx.send((16000, vec![value; len])).unwrap();
        }
        drop(tx);
        let settings = Settings {
            endpoint_ms: 750,
            ..Settings::default()
        };
        assert_eq!(
            listen_pauses(
                &engine,
                TranscribeOptions::new(),
                &settings,
                &mut rx,
                &updates
            )
            .await
            .unwrap(),
            "second"
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (updates, mut msgs) = tokio::sync::mpsc::unbounded_channel();
        for (value, len) in [(0.2, 3200), (0.0, 9600), (0.8, 3200)] {
            tx.send((16000, vec![value; len])).unwrap();
        }
        drop(tx);
        let text = tokio::time::timeout(
            Duration::from_secs(3),
            listen_pauses(
                &engine,
                TranscribeOptions::new(),
                &Settings::default(),
                &mut rx,
                &updates,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(text, "first second");
        assert_eq!(
            msgs.try_recv().unwrap(),
            Message::VoicePreview("first".into())
        );
        assert_eq!(msgs.try_recv().unwrap(), Message::VoicePreview(text));
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::{Message, Shortcuts};
    use crate::{
        Command,
        app::{voice::VoiceKey, workers::tests::model},
    };
    use ratatui_termina::termina::Event;
    use ratatui_termina::termina::event::{
        KeyCode, KeyEvent, KeyEventKind, KeyEventState, Modifiers,
    };

    #[test]
    fn space_taps_type_and_holds_record_once_until_release() {
        use KeyEventKind::{Press, Release, Repeat};
        for blank in [false, true] {
            let mut m = model();
            m.voice.settings.key = VoiceKey::Space;
            if !blank {
                m.update(Message::Paste("αβ".into()));
                m.update(Message::CursorLeft);
            }
            let mut shortcuts = Shortcuts::default();
            let mut key = |kind| {
                let event = Event::Key(KeyEvent {
                    code: KeyCode::Char(' '),
                    modifiers: Modifiers::empty(),
                    kind,
                    state: KeyEventState::NONE,
                });
                let mut msgs = vec![];
                shortcuts.input(&event, &m, &mut msgs);
                msgs.into_iter()
                    .flat_map(|msg| m.update(msg))
                    .collect::<Vec<_>>()
            };
            if !blank {
                assert_eq!(key(Press).len(), 0);
                assert_eq!(key(Release).len(), 0);
            }
            let mut commands = key(Press);
            commands.extend(key(Repeat));
            commands.extend(key(Repeat));
            commands.extend(key(Release));
            assert_eq!(commands, vec![Command::Record, Command::FinishRecording]);
            assert_eq!(m.input, if blank { "" } else { "α β" });
            m.update(Message::VoiceResult(Ok(Some(("hello".into(), false)))));
            assert_eq!(m.input, if blank { "hello" } else { "α hello β" });
        }
    }
}
