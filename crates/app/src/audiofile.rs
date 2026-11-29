//! Reading and writing WAV files (mono, engine sample rate).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Fft, FixedSync, Resampler};

/// Reads a WAV file, mixes it to mono and converts it to `sample_rate`.
pub fn read_mono(path: &Path, sample_rate: u32) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("nie można otworzyć {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample.max(1) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    let mono: Vec<f32> = interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect();
    if spec.sample_rate == sample_rate {
        Ok(mono)
    } else {
        resample(&mono, spec.sample_rate, sample_rate)
    }
}

pub fn resample(data: &[f32], from: u32, to: u32) -> Result<Vec<f32>> {
    if data.is_empty() || from == to {
        return Ok(data.to_vec());
    }
    let err = |e: &dyn std::fmt::Debug| anyhow!("zmiana częstotliwości próbkowania: {e:?}");
    let mut resampler = Fft::<f32>::new(from as usize, to as usize, 1024, 1, FixedSync::Input)
        .map_err(|e| err(&e))?;
    let input = vec![data.to_vec()];
    let in_len = data.len();
    let out_len = resampler.process_all_needed_output_len(in_len);
    let mut output = vec![vec![0.0f32; out_len]];
    let input_adapter = SequentialSliceOfVecs::new(&input, 1, in_len).map_err(|e| err(&e))?;
    let mut output_adapter =
        SequentialSliceOfVecs::new_mut(&mut output, 1, out_len).map_err(|e| err(&e))?;
    let (_, produced) = resampler
        .process_all_into_buffer(&input_adapter, &mut output_adapter, in_len, None)
        .map_err(|e| err(&e))?;
    let mut out = output.swap_remove(0);
    out.truncate(produced);
    Ok(out)
}

/// Writes 32-bit float mono WAV.
pub fn write_mono(path: &Path, data: &[f32], sample_rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("nie można zapisać {}", path.display()))?;
    for &s in data {
        writer.write_sample(s)?;
    }
    writer.finalize()?;
    Ok(())
}

/// WAV files under `dir` (a few levels deep), sorted by path.
pub fn list_wavs(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && depth > 0 {
                walk(&path, depth - 1, out);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 3, &mut out);
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip_and_resampling() {
        let dir = std::env::temp_dir().join(format!("looper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        let tone: Vec<f32> = (0..44_100)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin() * 0.5)
            .collect();
        write_mono(&path, &tone, 44_100).unwrap();

        assert_eq!(read_mono(&path, 44_100).unwrap(), tone);
        let at_48k = read_mono(&path, 48_000).unwrap();
        assert!(
            (at_48k.len() as i64 - 48_000).abs() <= 2,
            "len {}",
            at_48k.len()
        );
        let peak = at_48k.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.02, "peak {peak}");
        assert_eq!(list_wavs(&dir), vec![path]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
