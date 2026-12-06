//! WAV loading, mono downmix and sample rate conversion for the audio profile.

use std::path::Path;

use anyhow::{bail, Context};

/// Load a WAV file, downmix to mono and return 16 bit samples plus the source rate.
///
/// Only WAV is supported on purpose: it keeps the dependency footprint small and avoids
/// depending on codec libraries. Convert other formats beforehand, e.g.
/// `ffmpeg -i input.mp3 -ac 1 -ar 8000 output.wav`.
pub fn load_mono(path: &Path) -> anyhow::Result<(Vec<i16>, u32)> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension != "wav" {
        bail!(
            "只支持 WAV 输入（当前: {extension}）。请先转换: ffmpeg -i input -ac 1 -ar 8000 out.wav"
        );
    }
    let reader = hound::WavReader::open(path)
        .with_context(|| format!("无法打开 WAV: {}", path.display()))?;
    let spec = reader.spec();
    if spec.channels == 0 {
        bail!("WAV 没有声道");
    }

    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 8) => reader
            .into_samples::<i8>()
            .map(|s| s.map(|v| v as f32 / 128.0))
            .collect::<Result<_, _>>()?,
        (hound::SampleFormat::Int, 16) => reader
            .into_samples::<i16>()
            .map(|s| s.map(|v| v as f32 / 32768.0))
            .collect::<Result<_, _>>()?,
        (hound::SampleFormat::Int, 24 | 32) => reader
            .into_samples::<i32>()
            .map(|s| s.map(|v| v as f32 / 2147483648.0))
            .collect::<Result<_, _>>()?,
        (hound::SampleFormat::Float, 32) => {
            reader.into_samples::<f32>().collect::<Result<_, _>>()?
        }
        (format, bits) => bail!("不支持的 WAV 采样格式: {format:?}/{bits} bit"),
    };

    let channels = spec.channels as usize;
    let mono: Vec<i16> = interleaved
        .chunks(channels)
        .map(|frame| {
            let sum: f32 = frame.iter().sum();
            let value = (sum / channels as f32 * 32767.0).clamp(-32768.0, 32767.0);
            value as i16
        })
        .collect();
    Ok((mono, spec.sample_rate))
}

/// Linear resampler. Good enough for narrow band speech at these ratios.
pub fn resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let out_len = ((input.len() as f64) * ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let position = i as f64 / ratio;
        let index = position.floor() as usize;
        let fraction = position - index as f64;
        let a = input[index.min(input.len() - 1)] as f64;
        let b = input[(index + 1).min(input.len() - 1)] as f64;
        out.push((a + (b - a) * fraction).round() as i16);
    }
    out
}

/// Write 16 bit mono WAV (used by the offline decoder test harness and `ct recv --audio`).
pub fn write_wav(path: &Path, samples: &[i16], rate: u32) -> anyhow::Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("无法创建 WAV: {}", path.display()))?;
    for &sample in samples {
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_length_and_tone() {
        let input: Vec<i16> = (0..8000)
            .map(|i| (10000.0 * (i as f32 * 0.1).sin()) as i16)
            .collect();
        let out = resample(&input, 8000, 6000);
        assert_eq!(out.len(), 6000);
        assert!(out.iter().any(|&s| s != 0));
    }

    #[test]
    fn noop_resample() {
        let input = vec![1i16, 2, 3];
        assert_eq!(resample(&input, 8000, 8000), input);
    }
}
