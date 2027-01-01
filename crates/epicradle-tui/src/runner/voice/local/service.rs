//! One user-private speech worker per epiCradle data directory. The TUI owns
//! microphone permission, playback, Lite requests and cancellation. Each
//! inference gets its own stream. A separate connection pins the idle timer.
use super::{
    Arc, Duration, Engines, Message, Playback, Settings, UnboundedSender, recognize, synthesize,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{Mutex, mpsc},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    format!("Voice service · {e}")
}

#[derive(Serialize, Deserialize)]
enum Request {
    Status,
    Stop,
    Hold,
    Policy(u32, bool),
    Prepare(bool, String),
    Listen(Settings),
    Say(Settings, String),
}
#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Text(String),
    Metadata(String, Vec<String>),
    Backend(String),
    Preview(String),
    Audio,
    Done,
    Error(String),
}

async fn send(w: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(value).map_err(err)?;
    frame(w, &data).await
}
async fn frame(w: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    if data.len() > 32 * 1024 * 1024 {
        return Err(err("frame too large"));
    }
    w.write_u32(data.len() as u32).await.map_err(err)?;
    w.write_all(data).await.map_err(err)
}
async fn read(r: &mut (impl AsyncRead + Unpin), limit: usize) -> Result<Vec<u8>> {
    let len = r.read_u32().await.map_err(err)? as usize;
    if len > limit {
        return Err(err("invalid frame length"));
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await.map_err(err)?;
    Ok(buf)
}
async fn reply(r: &mut (impl AsyncRead + Unpin)) -> Result<Reply> {
    match serde_json::from_slice(&read(r, 1024 * 1024).await?).map_err(err)? {
        Reply::Error(e) => Err(e),
        other => Ok(other),
    }
}

fn socket(root: &Path) -> PathBuf {
    root.join("voice-v1/service.sock")
}
fn private_dir(root: &Path) -> Result<PathBuf> {
    let dir = root.join("voice-v1");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(err)?;
    let meta = fs::symlink_metadata(&dir).map_err(err)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(err("voice-v1 must be a private directory (0700)"));
    }
    Ok(dir)
}

async fn connect(root: &Path) -> Result<UnixStream> {
    private_dir(root)?;
    let path = socket(root);
    match UnixStream::connect(&path).await {
        Ok(stream) => return Ok(stream),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(err(e)),
    }
    let mut child = epicradle_types::process::command(std::env::current_exe().map_err(err)?);
    child.env_clear();
    for key in [
        "HOME",
        "PATH",
        "TMPDIR",
        "USER",
        "HF_HOME",
        "HF_HUB_CACHE",
        "HUGGINGFACE_HUB_CACHE",
        "XDG_CACHE_HOME",
        "MLX_METAL_PATH",
        #[cfg(target_os = "linux")]
        "LD_LIBRARY_PATH",
        #[cfg(target_os = "linux")]
        "CUDA_VISIBLE_DEVICES",
    ] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    let mut child = child
        .current_dir("/")
        .arg("--data-dir")
        .arg(std::path::absolute(root).map_err(err)?)
        .args(["voice", "serve"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    for _ in 0..100 {
        sleep(Duration::from_millis(30)).await;
        if let Ok(stream) = UnixStream::connect(&path).await {
            return Ok(stream);
        }
    }
    Err(err("startup failed, run epicradle voice serve for details"))
}

#[derive(Clone)]
pub(in crate::runner::voice) struct Client {
    root: PathBuf,
    hold: Arc<Mutex<Option<UnixStream>>>,
}
impl Client {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            hold: Arc::default(),
        }
    }
    // Acquiring the lease starts the process independently of model preloading.
    // Serialize it with the first model requests and with explicit shutdown.
    pub(in crate::runner::voice) async fn start(&self) -> Result<()> {
        let mut hold = self.hold.lock().await;
        if hold.as_ref().is_some_and(
            |s| matches!(s.try_read(&mut [0;1]), Err(e) if e.kind()==io::ErrorKind::WouldBlock),
        ) {
            return Ok(());
        }
        let mut stream = connect(&self.root).await?;
        send(&mut stream, &Request::Hold).await?;
        *hold = Some(stream);
        Ok(())
    }

    pub(in crate::runner::voice) async fn stop(&self) -> Result<String> {
        let mut hold = self.hold.lock().await;
        *hold = None;
        control(&self.root, true).await
    }

    async fn open(&self) -> Result<UnixStream> {
        self.start().await?;
        match UnixStream::connect(socket(&self.root)).await {
            Ok(stream) => Ok(stream),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                // A stopped worker's lease can look readable one event-loop tick late.
                self.hold.lock().await.take();
                self.start().await?;
                UnixStream::connect(socket(&self.root)).await.map_err(err)
            }
            Err(e) => Err(err(e)),
        }
    }
    pub(super) async fn prepare(&self, tts: bool, key: String) -> Result<(String, Vec<String>)> {
        let mut stream = self.open().await?;
        send(&mut stream, &Request::Prepare(tts, key)).await?;
        match reply(&mut stream).await? {
            Reply::Metadata(name, options) => Ok((name, options)),
            _ => Err(err("missing model details")),
        }
    }
    pub(super) async fn listen(
        &self,
        s: &Settings,
        input: &mut mpsc::UnboundedReceiver<(u32, Vec<f32>)>,
        updates: &UnboundedSender<Message>,
    ) -> Result<String> {
        let mut stream = self.open().await?;
        send(&mut stream, &Request::Listen(s.clone())).await?;
        let (mut reader, mut writer) = stream.split();
        let upload = async {
            while let Some((rate, samples)) = input.recv().await {
                let mut data = Vec::with_capacity(4 + samples.len() * 4);
                data.extend_from_slice(&rate.to_le_bytes());
                for sample in samples {
                    data.extend_from_slice(&sample.to_le_bytes());
                }
                frame(&mut writer, &data).await?;
            }
            frame(&mut writer, &[]).await?;
            std::future::pending::<Result<String>>().await
        };
        let receive = async {
            loop {
                match reply(&mut reader).await? {
                    Reply::Preview(text) => {
                        let _ = updates.send(Message::VoicePreview(text));
                    }
                    Reply::Backend(name) => {
                        let _ = updates.send(Message::VoiceEngine(name));
                    }
                    Reply::Text(text) => return Ok(text),
                    _ => return Err(err("unexpected transcript response")),
                }
            }
        };
        tokio::select! { biased; result=receive=>result, result=upload=>result }
    }
    pub(super) async fn say(&self, s: &Settings, text: &str) -> Result<()> {
        let mut stream = self.open().await?;
        send(&mut stream, &Request::Say(s.clone(), text.to_owned())).await?;
        let mut playback = Playback::new(s);
        loop {
            match reply(&mut stream).await? {
                Reply::Audio => {
                    let bytes = read(&mut stream, 32 * 1024 * 1024).await?;
                    playback
                        .push(epichord::Samples::from_wav_bytes(&bytes).map_err(err)?)
                        .await?;
                }
                Reply::Done => return playback.finish().await,
                _ => return Err(err("unexpected synthesis response")),
            }
        }
    }
}

async fn receive_audio(
    r: &mut (impl AsyncRead + Unpin),
    tx: UnboundedSender<(u32, Vec<f32>)>,
) -> Result<()> {
    let mut total = 0;
    let mut rate = None;
    loop {
        let data = read(r, 4 * 1024 * 1024).await?;
        if data.is_empty() {
            return Ok(());
        }
        let (words, remainder) = data.as_chunks::<4>();
        let [header, words @ ..] = words else {
            return Err(err("invalid microphone block"));
        };
        if words.is_empty() || !remainder.is_empty() {
            return Err(err("invalid microphone block"));
        }
        let hz = u32::from_le_bytes(*header);
        total += words.len();
        if !(8_000..=384_000).contains(&hz)
            || rate.replace(hz).is_some_and(|old| old != hz)
            || total > hz as usize * 120
        {
            return Err(err("invalid recording rate or duration"));
        }
        let samples = words.iter().copied().map(f32::from_le_bytes).collect();
        tx.send((hz, samples)).map_err(err)?;
    }
}

async fn transcription(stream: &mut UnixStream, engines: Engines, s: Settings) -> Result<()> {
    let (mut reader, mut writer) = stream.split();
    let (tx, mut input) = mpsc::unbounded_channel();
    let (updates, mut events) = mpsc::unbounded_channel();
    let work = recognize(&engines, &s, &mut input, &updates);
    tokio::pin!(work);
    let upload = async {
        receive_audio(&mut reader, tx).await?;
        let _ = reader.read_u8().await;
        Err::<(), _>(err("recording cancelled"))
    };
    tokio::pin!(upload);
    loop {
        tokio::select! {
            result=&mut upload=>return result,
            result=&mut work=>return send(&mut writer,&Reply::Text(result?)).await,
            Some(event)=events.recv()=>match event {
                Message::VoicePreview(text)=>send(&mut writer,&Reply::Preview(text)).await?,
                Message::VoiceEngine(name)=>send(&mut writer,&Reply::Backend(name)).await?,
                _=>{}
            }
        }
    }
}

struct State {
    engines: Engines,
    idle: Option<Duration>,
}
impl State {
    fn policy(&mut self, minutes: u32, keep: bool) {
        self.idle = (!keep).then(|| Duration::from_secs(u64::from(minutes.max(1)) * 60));
    }
    fn status(&self) -> String {
        let model = |i: usize| {
            let (key, cache) = &self.engines.slots[i];
            if let Some(engine) = cache.get() {
                if let Some(info) = engine.speech_to_text_info() {
                    return info.model.clone();
                }
                if let Some(info) = engine.text_to_speech_info() {
                    return info.model.clone();
                }
            }
            if key.is_empty() {
                "not loaded".into()
            } else {
                format!("{key} (not initialized)")
            }
        };
        format!(
            "Voice service running · PID {} · {}\nSTT · {}\nTTS · {}",
            std::process::id(),
            self.idle.map_or_else(
                || "resident".into(),
                |d| format!("idle timeout {} min", d.as_secs() / 60)
            ),
            model(0),
            model(1)
        )
    }
}

async fn handle(
    stream: &mut UnixStream,
    state: Arc<Mutex<State>>,
    cancel: CancellationToken,
) -> Result<()> {
    let bytes = timeout(Duration::from_secs(10), read(stream, 1024 * 1024))
        .await
        .map_err(err)??;
    let request: Request = serde_json::from_slice(&bytes).map_err(err)?;
    match request {
        Request::Hold => {
            let _ = stream.read_u8().await;
            Ok(())
        }
        Request::Stop => {
            send(stream, &Reply::Done).await?;
            cancel.cancel();
            Ok(())
        }
        Request::Status => {
            let info = state.lock().await.status();
            send(stream, &Reply::Text(info)).await
        }
        Request::Policy(minutes, keep) => {
            state.lock().await.policy(minutes, keep);
            send(stream, &Reply::Done).await
        }
        Request::Prepare(tts, key) => {
            let engines = state.lock().await.engines.select(tts, &key);
            let (name, choices) = engines.prepare_local(tts).await?;
            send(stream, &Reply::Metadata(name, choices)).await
        }
        Request::Listen(s) => {
            let engines = state.lock().await.engines.select(false, s.recognizer());
            timeout(Duration::from_secs(240), transcription(stream, engines, s))
                .await
                .map_err(err)?
        }
        Request::Say(s, text) => {
            let engines = state.lock().await.engines.select(true, s.synthesizer());
            let (mut r, mut w) = stream.split();
            let speak = async {
                let mut speech = synthesize(&engines, &s, &text).await?;
                let mut produced = false;
                while let Some(clip) = speech.next_async().await.map_err(err)? {
                    produced = true;
                    send(&mut w, &Reply::Audio).await?;
                    frame(&mut w, &clip.to_wav_f32().map_err(err)?).await?;
                }
                if !produced {
                    return Err(err("speech model returned no audio"));
                }
                send(&mut w, &Reply::Done).await
            };
            tokio::select! { result=speak=>result,_=r.read_u8()=>Ok(()) }
        }
    }
}

async fn serve(root: &Path, s: &Settings) -> Result<()> {
    let dir = private_dir(root)?;
    let lock = fs::File::create(dir.join("lock")).map_err(err)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(err(e)),
    }
    let path = socket(root);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
        fs::remove_file(&path).map_err(err)?;
    }
    let listener = UnixListener::bind(&path).map_err(err)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(err)?;
    let mut state = State {
        engines: Engines::default(),
        idle: None,
    };
    state.policy(s.idle_minutes, s.keep_resident);
    #[cfg(target_os = "macos")]
    if s.start_at_login && s.background {
        for (tts, key) in [(false, s.recognizer()), (true, s.synthesizer())] {
            if s.preload(tts) {
                let engines = state.engines.select(tts, key);
                tokio::spawn(async move {
                    let _ = engines.prepare_local(tts).await;
                });
            }
        }
    }
    let result = run(listener, state).await;
    let _ = fs::remove_file(path);
    result
}
async fn run(listener: UnixListener, state: State) -> Result<()> {
    let state = Arc::new(Mutex::new(state));
    let cancel = CancellationToken::new();
    let mut tasks = JoinSet::new();
    loop {
        let idle = state.lock().await.idle;
        tokio::select! {
            biased;
            ()=cancel.cancelled()=>break,
            Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
            client=listener.accept(),if tasks.len()<128=>{
                let (mut stream,_)=client.map_err(err)?;
                let state=state.clone();
                let cancel=cancel.clone();
                tasks.spawn(async move{
                    if let Err(e)=handle(&mut stream,state,cancel).await {
                        let _=send(&mut stream,&Reply::Error(e)).await;
                    }
                });
            }
            ()=sleep(idle.unwrap_or_default()),if tasks.is_empty() && idle.is_some()=>break
        }
    }
    tasks.shutdown().await;
    Ok(())
}

async fn control(root: &Path, stop: bool) -> Result<String> {
    if root.join("voice-v1").exists() {
        private_dir(root)?;
    }
    let mut stream = match UnixStream::connect(socket(root)).await {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok("Voice service stopped".into());
        }
        Err(e) => return Err(err(e)),
    };
    send(
        &mut stream,
        &if stop { Request::Stop } else { Request::Status },
    )
    .await?;
    match timeout(Duration::from_secs(5), reply(&mut stream))
        .await
        .map_err(err)??
    {
        Reply::Text(info) if !stop => Ok(info),
        Reply::Done if stop => {
            // The server removes its socket after active streams have been dropped.
            for _ in 0..100 {
                if !socket(root).try_exists().map_err(err)? {
                    return Ok("Voice service stopped".into());
                }
                sleep(Duration::from_millis(20)).await;
            }
            Err(err(
                "shutdown requested but the service socket is still present",
            ))
        }
        _ => Err(err("unexpected control reply")),
    }
}

pub async fn voice_command(action: &str, root: &Path) -> Result<()> {
    if action == "models" {
        let (stt, tts) = super::super::discover();
        let mut installed = stt
            .into_iter()
            .map(|m| ("STT", m))
            .chain(tts.into_iter().map(|m| ("TTS", m)))
            .collect::<std::collections::BTreeSet<_>>();
        for model in epichord::hub::supported_models() {
            let task = if model.task == epichord::Task::SpeechToText.name() {
                "STT"
            } else {
                "TTS"
            };
            let status = if installed.remove(&(task, model.repo.to_owned())) {
                "installed"
            } else {
                "not installed"
            };
            println!("{task} · {status} · {}", model.repo);
        }
        for (task, model) in installed {
            println!("{task} · installed · {model}");
        }
        return Ok(());
    }
    if matches!(action, "status" | "stop") {
        println!("{}", control(root, action == "stop").await?);
        return Ok(());
    }
    let s = epicradle_types::EpiCradleSettings::load_file(&root.join("config.json"))?
        .voice
        .unwrap_or_default();
    if action == "serve" {
        return serve(root, &s).await;
    }
    let client = Client::new(root.to_owned());
    if action == "check" {
        return check(&client, &s).await;
    }
    if action == "test" {
        let mut engines = Engines::default();
        if s.background {
            engines.client = Some(client);
        }
        println!("Testing {} at {}×", s.voice, s.speed);
        return super::output(
            &engines.select(true, s.synthesizer()),
            &s,
            crate::app::voice::speaker_sample(&s),
        )
        .await;
    }
    let mut stream = client.open().await?;
    send(
        &mut stream,
        &Request::Policy(s.idle_minutes, s.keep_resident),
    )
    .await?;
    reply(&mut stream).await?;
    let mut failures = vec![];
    for (tts, label, key) in [
        (false, "STT", s.recognizer()),
        (true, "TTS", s.synthesizer()),
    ] {
        if action == "warm" || s.preload(tts) {
            println!("{label} · Loading model · {key}");
            match client.prepare(tts, key.to_owned()).await {
                Ok((name, _)) => println!("{label} · {name} · warm-up requested"),
                Err(e) => failures.push(format!("{label} · {e}")),
            }
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    println!("Voice service running");
    Ok(())
}

// RunAtLoad intentionally has no KeepAlive. A manual stop or idle exit
// must remain stopped until the next request.
#[cfg(target_os = "macos")]
pub(crate) fn login(config: &Path, enabled: bool) -> Result<()> {
    use std::{fmt::Write as _, io::Write as _};
    let home = std::env::var_os("HOME").ok_or("Missing home directory")?;
    let dir = PathBuf::from(home).join("Library/LaunchAgents");
    let path = dir.join("dev.epicradle.voice.plist");
    if !enabled {
        if path.try_exists().map_err(err)? {
            fs::remove_file(path).map_err(err)?;
        }
        return Ok(());
    }
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let root = std::path::absolute(config.parent().ok_or("Invalid config path")?).map_err(err)?;
    let exe = std::env::current_exe().map_err(err)?;
    let mut env = String::new();
    for key in [
        "HF_HOME",
        "HF_HUB_CACHE",
        "HUGGINGFACE_HUB_CACHE",
        "XDG_CACHE_HOME",
    ] {
        if let Ok(value) = std::env::var(key) {
            write!(env, "<key>{key}</key><string>{}</string>", escape(&value)).map_err(err)?;
        }
    }
    fs::create_dir_all(&dir).map_err(err)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(err)?;
    write!(file,r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>dev.epicradle.voice</string>
<key>ProgramArguments</key><array><string>{}</string><string>--data-dir</string><string>{}</string><string>voice</string><string>serve</string></array>
<key>EnvironmentVariables</key><dict>{env}</dict>
<key>RunAtLoad</key><true/>
</dict></plist>"#,escape(&exe.to_string_lossy()),escape(&root.to_string_lossy())).map_err(err)?;
    file.persist(path).map_err(err)?;
    Ok(())
}

pub(crate) fn policy(path: &Path, s: &Settings) {
    let Some(root) = path.parent() else { return };
    let path = socket(root);
    let request = Request::Policy(s.idle_minutes, s.keep_resident && s.background);
    tokio::spawn(async move {
        if let Ok(mut stream) = UnixStream::connect(path).await {
            let _ = send(&mut stream, &request).await;
            let _ = reply(&mut stream).await;
        }
    });
}

// Exercise the real worker and both models without opening either audio device.
async fn check(client: &Client, s: &Settings) -> Result<()> {
    let start = std::time::Instant::now();
    let mut stream = client.open().await?;
    send(
        &mut stream,
        &Request::Say(
            s.clone(),
            "The voice service is ready for the next task.".into(),
        ),
    )
    .await?;
    let (tx, mut input) = mpsc::unbounded_channel();
    let mut seconds = 0.;
    loop {
        match reply(&mut stream).await? {
            Reply::Audio => {
                let clip =
                    epichord::Samples::from_wav_bytes(&read(&mut stream, 32 * 1024 * 1024).await?)
                        .map_err(err)?;
                if !clip.level().is_finite() || clip.level() < 0.0001 {
                    return Err(err("silent or invalid synthesis"));
                }
                seconds += clip.duration();
                tx.send((clip.rate, clip.values)).map_err(err)?;
            }
            Reply::Done => break,
            _ => return Err(err("unexpected response")),
        }
    }
    drop(tx);
    println!(
        "Synthesized {seconds:.2}s of audio in {:.2}s",
        start.elapsed().as_secs_f64()
    );
    let (updates, _) = mpsc::unbounded_channel();
    let start = std::time::Instant::now();
    let text = client.listen(s, &mut input, &updates).await?;
    if text.trim().is_empty() {
        return Err(err("empty transcript"));
    }
    println!(
        "Transcribed in {:.2}s · {text}",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use epichord::{
        CancelToken, Engine, Samples, SpeakOptions, SpeechToTextInfo, TextToSpeechInfo, Transcript,
        VoiceInfo,
        backend::{SpeechToText, SttRequest, TextToSpeech},
    };
    struct Dummy;
    impl SpeechToText for Dummy {
        fn transcribe(&mut self, r: &SttRequest, _: &CancelToken) -> epichord::Result<Transcript> {
            Ok(Transcript::new(format!("{} frames", r.audio.len())))
        }
    }
    impl TextToSpeech for Dummy {
        fn synthesize(
            &mut self,
            text: &str,
            _: &SpeakOptions,
            _: &CancelToken,
            sink: &mut dyn FnMut(Samples) -> epichord::Result<()>,
        ) -> epichord::Result<()> {
            sink(Samples::new(vec![0.25; text.len() * 100], 24000))
        }
    }
    #[tokio::test]
    async fn shared_worker_streams_both_directions_and_pins_until_disconnect() {
        // Keep the Unix socket path short even when the host sets a long TMPDIR.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        private_dir(dir.path()).unwrap();
        let listener = UnixListener::bind(socket(dir.path())).unwrap();
        let mut engines = Engines::default();
        let stt = Engine::custom()
            .speech_to_text(SpeechToTextInfo::custom("fixture", 30.), || Dummy)
            .build()
            .unwrap();
        let tts = Engine::custom()
            .text_to_speech(
                TextToSpeechInfo::custom(
                    "speaker",
                    24000,
                    VoiceInfo {
                        id: "af_heart".into(),
                        language: "en-US".into(),
                        gender: None,
                    },
                ),
                || Dummy,
            )
            .build()
            .unwrap();
        for (i, key, engine) in [(0, "nano", stt), (1, "auto", tts)] {
            engines.slots[i].0 = key.into();
            assert!(engines.slots[i].1.set(engine).is_ok());
        }
        let worker = tokio::spawn(run(
            listener,
            State {
                engines,
                idle: Some(Duration::from_millis(100)),
            },
        ));
        let client = Client::new(dir.path().into());
        let second = Client::new(dir.path().into());
        assert_eq!(
            client.prepare(false, "nano".into()).await.unwrap().0,
            "fixture"
        );
        assert_eq!(
            second.prepare(false, "nano".into()).await.unwrap().0,
            "fixture"
        );
        let (tx, mut input) = mpsc::unbounded_channel();
        let (updates, mut rx) = mpsc::unbounded_channel();
        let settings = Settings::default();
        let feed = async {
            tx.send((16000, vec![0.1; 8000])).unwrap();
            while let Some(msg) = rx.recv().await {
                if let Message::VoicePreview(text) = msg {
                    assert_eq!(text, "8000 frames");
                    break;
                }
            }
            tx.send((16000, vec![0.3; 1600])).unwrap();
            drop(tx);
        };
        let (text, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(client.listen(&settings, &mut input, &updates), feed)
        })
        .await
        .unwrap();
        assert_eq!(text.unwrap(), "9600 frames");
        drop(client);
        sleep(Duration::from_millis(150)).await;
        assert!(!worker.is_finished());
        let mut stream = second.open().await.unwrap();
        send(&mut stream, &Request::Say(settings, "hello".into()))
            .await
            .unwrap();
        assert!(matches!(reply(&mut stream).await.unwrap(), Reply::Audio));
        let clip = Samples::from_wav_bytes(&read(&mut stream, 10000).await.unwrap()).unwrap();
        assert_eq!(clip.values, vec![0.25; 500]);
        assert!(matches!(reply(&mut stream).await.unwrap(), Reply::Done));
        let timing = Settings {
            sentence_pause_ms: Some(100),
            paragraph_pause_ms: Some(250),
            ssml_breaks: true,
            ..Settings::default()
        };
        let mut playback = Playback::new(&timing);
        let mut timed = second.open().await.unwrap();
        send(
            &mut timed,
            &Request::Say(
                timing,
                "One. Two.\n\nThree. <break time='0.35s'/> Four.".into(),
            ),
        )
        .await
        .unwrap();
        for (words, gap) in [(4, 2400), (4, 6000), (6, 8400), (5, 0)] {
            assert!(matches!(reply(&mut timed).await.unwrap(), Reply::Audio));
            let clip = Samples::from_wav_bytes(&read(&mut timed, 65536).await.unwrap()).unwrap();
            assert_eq!(clip.len(), words * 100 + gap);
            assert!(clip.values[words * 100..].iter().all(|v| *v == 0.));
            playback.push(clip).await.unwrap();
        }
        assert!(matches!(reply(&mut timed).await.unwrap(), Reply::Done));
        assert_eq!(playback.pending.unwrap().len(), 18700);
        drop(second);
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[test]
    fn local_speech_excerpt_uses_only_prose() {
        assert_eq!(
            super::super::spoken_excerpt("**Build passed.**\nDetails").as_deref(),
            Some("Build passed.")
        );
        assert_eq!(super::super::spoken_excerpt("```rust\nrun()\n```"), None);
    }
}
