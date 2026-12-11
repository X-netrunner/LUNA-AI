//! tts/piper.rs — TTS via Kokoro (replaces Piper)
//!
//! Kokoro runs via Python subprocess using the kokoro-onnx package.
//! Text is passed via the LUNA_TTS_TEXT env var — never interpolated
//! into the script string — so apostrophes, quotes, and special chars
//! can't break the Python syntax.

use anyhow::{Context, Result};
use std::process::Stdio;

/// Speak text using Kokoro TTS
pub async fn speak(text: &str, config: &crate::config::LunaConfig) -> Result<()> {
    let path = synthesize_to_file(text, config).await?;
    play_wav(&path).await?;
    tokio::fs::remove_file(&path).await.ok();
    Ok(())
}

/// Synthesize text to a temp wav file, return the path
pub async fn synthesize_to_file(text: &str, config: &crate::config::LunaConfig) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        anyhow::bail!("Empty text — skipping TTS");
    }
    let out_path = format!("/tmp/luna_tts_{}.wav", uuid::Uuid::new_v4());
    let model = config.voice.piper_model.to_string_lossy().into_owned();

    let voice = config.voice.piper_bin.to_string_lossy().into_owned();
    let voice = if voice.is_empty() || voice == "/usr/bin/piper-tts" {
        "af_heart".to_string()
    } else {
        voice
    };

    let voices_bin = model.replace("kokoro-v1.0.onnx", "voices-v1.0.bin");

    let home = dirs::home_dir().unwrap_or_default();
    let tts_env_python = home.join(".local/share/luna/tts_env/bin/python3");
    let rvc_env_python = home.join(".local/share/luna/rvc_env/bin/python3");
    let system_python = std::path::Path::new("/usr/bin/python3");

    let python = if tts_env_python.exists() {
        tts_env_python.to_string_lossy().into_owned()
    } else if rvc_env_python.exists() {
        rvc_env_python.to_string_lossy().into_owned()
    } else if system_python.exists() {
        system_python.to_string_lossy().into_owned()
    } else {
        "python3".to_string()
    };

    let out = out_path.clone();

    // All dynamic inputs are passed via env vars — never interpolated into the
    // Python source string.
    let script = r#"
import os
from kokoro_onnx import Kokoro
import soundfile as sf
model = os.environ['LUNA_TTS_MODEL']
voices_bin = os.environ['LUNA_TTS_VOICES']
voice = os.environ['LUNA_TTS_VOICE']
out_path = os.environ['LUNA_TTS_OUT']
text = os.environ['LUNA_TTS_TEXT']
try:
    import onnxruntime as ort
    avail = ort.get_available_providers()
    providers = [p for p in ('CUDAExecutionProvider', 'ROCMExecutionProvider') if p in avail] + ['CPUExecutionProvider']
    sess = ort.InferenceSession(model, providers=providers)
    kokoro = Kokoro.from_session(sess, voices_bin)
except Exception:
    kokoro = Kokoro(model, voices_bin)
samples, sr = kokoro.create(text, voice=voice, speed=1.0, lang='en-us')
sf.write(out_path, samples, sr)
"#;

    let output = tokio::process::Command::new(&python)
        .arg("-c")
        .arg(script)
        .env("LUNA_TTS_TEXT", text)
        .env("LUNA_TTS_MODEL", model)
        .env("LUNA_TTS_VOICES", &voices_bin)
        .env("LUNA_TTS_VOICE", voice)
        .env("LUNA_TTS_OUT", &out)
        .stdin(Stdio::null())
        .output()
        .await
        .context("Failed to spawn python kokoro")?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("Kokoro TTS failed: {}", err.trim());
    }

    Ok(out_path)
}

/// Play a wav file using rodio
async fn play_wav(path: &str) -> Result<()> {
    let path = path.to_string();
    tokio::task::spawn_blocking(move || {
        use rodio::{Decoder, OutputStream, Sink};
        use std::fs::File;
        use std::io::BufReader;

        let (_stream, stream_handle) =
            OutputStream::try_default().context("No audio output device found")?;
        let sink = Sink::try_new(&stream_handle).context("Failed to create audio sink")?;
        let file = BufReader::new(
            File::open(&path).with_context(|| format!("Failed to open wav: {}", path))?,
        );
        let source = Decoder::new(file).context("Failed to decode wav")?;
        sink.append(source);
        sink.sleep_until_end();
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("Audio playback panicked")??;

    Ok(())
}
