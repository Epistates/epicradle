# epiCradle

[Watch the 37-second intro](../epicradle-intro.mp4) · [Explore the features and CLI commands](FEATURES.md)

epiCradle is an AI coding assistant for your terminal. Three agents start on different local models. Watch the developer switch cloud providers by role, then [dictate a dark mode request](../GUIDE.md#terminal-dictation-and-spoken-summaries) on a voice-enabled build. The illustrated session follows the request through parallel work, edit approval and rewind. The reel accelerates through 36 more features, repeats the list in 1½ seconds and fades to black. The last card shows the launch command, epiCradle’s [choice of MIT or Apache-2.0](../../LICENSE) and the planned repository at [github.com/epistates/epicradle](https://github.com/epistates/epicradle).

## Edit or render

From this directory, use Node.js, npm, FFmpeg and a Chrome-compatible browser. The scripts run HyperFrames 0.10.69. The first run needs network access for the CLI and the pinned GSAP script.

```sh
npm run dev
npm run check
npm run render
npm run render:4k
```

The standard render writes `docs/epicradle-intro.mp4` at 1080p and 30 fps. The 60 fps master goes to `dist/epicradle-intro-4k.mp4`, outside version control. Both use the same 37-second timeline.

To reproduce the smaller web copy linked above, run `npm run render:4k` followed by `npm run encode:web`. FFmpeg downsamples the master and prompts before replacing the 1080p file. After changing the video, refresh the README poster from the frame at 1.5 seconds.

```sh
ffmpeg -ss 1.5 -i ../epicradle-intro.mp4 -frames:v 1 -q:v 3 poster.jpg
```

- [index.html](index.html) sets scene timing, type, brand mark and audio.
- [compositions](compositions) holds each shot and its local GSAP timeline.
- [models.html](compositions/models.html) lists each team in order of orchestrator, coder and reviewer. Times are relative to the start of the shot.
- [voice.html](compositions/voice.html) syncs the waveform and word timings to the spoken cue. With auto-send enabled, the same prompt continues into [workers.html](compositions/workers.html).
- [reel.html](compositions/reel.html) pairs each label with an SVG and a duration in 30 fps frames. The first pass totals 342 frames. The same rows wrap for a 45-frame repeat with a six-frame fade at the end. Hold black for 15 frames to bring the title back at 33.5 seconds.
- [launch.html](compositions/launch.html) holds the closing title and repository link. The MP4 displays the URL as text.
- [sculpture.js](sculpture.js) draws the glass ribbon around both titles and synchronizes the typing cursor.
- [SPEC.md](SPEC.md) lists the cuts. [REVIEW.md](REVIEW.md) covers playback checks.

The local soundtrack combines original music and spoken audio generated with Sound, plus synthesized keyboard and transition effects. Space Grotesk and JetBrains Mono include their SIL Open Font Licenses in [assets](assets).
