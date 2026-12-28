//! Audio adapters for the single TCI radio connection (COP-282).
use anyhow::Result;
use coppa_audio::{
    resampler::{ResamplingSink, ResamplingSource},
    AudioSink, AudioSource, PlaybackProgress,
};
use coppa_radio::tci::{TciClient, TciRxAudio, TciTxAudio};

pub struct TciSource(TciRxAudio);
impl AudioSource for TciSource {
    fn read(&mut self, out: &mut [f32]) -> Result<usize> {
        self.0.read(out)
    }
    fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}

pub struct TciSink(TciTxAudio);
impl TciSink {
    fn playback_progress(&self) -> Result<PlaybackProgress> {
        let p = self.0.progress()?;
        Ok(PlaybackProgress {
            consumed_samples: p.consumed,
            remaining: p.remaining,
        })
    }
}
impl AudioSink for TciSink {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        self.0.write(samples)
    }
    fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
    fn discard_buffered(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.0.discard()?))
    }
}

pub enum TciInput {
    Direct(TciSource),
    Resampled(Box<ResamplingSource<TciSource>>),
}
impl AudioSource for TciInput {
    fn read(&mut self, out: &mut [f32]) -> Result<usize> {
        match self {
            Self::Direct(s) => s.read(out),
            Self::Resampled(s) => s.read(out),
        }
    }
    fn sample_rate(&self) -> u32 {
        match self {
            Self::Direct(s) => s.sample_rate(),
            Self::Resampled(s) => s.sample_rate(),
        }
    }
    fn start(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => s.start(),
            Self::Resampled(s) => s.start(),
        }
    }
    fn stop(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => s.stop(),
            Self::Resampled(s) => s.stop(),
        }
    }
}

pub enum TciOutput {
    Direct(TciSink),
    Resampled(Box<ResamplingSink<TciSink>>),
}
impl TciOutput {
    pub fn playback_progress(&self) -> Result<PlaybackProgress> {
        match self {
            Self::Direct(s) => s.playback_progress(),
            Self::Resampled(s) => Ok(s.progress_from_hardware(s.inner().playback_progress()?)),
        }
    }
}
impl AudioSink for TciOutput {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        match self {
            Self::Direct(s) => s.write(samples),
            Self::Resampled(s) => s.write(samples),
        }
    }
    fn sample_rate(&self) -> u32 {
        match self {
            Self::Direct(s) => s.sample_rate(),
            Self::Resampled(s) => s.sample_rate(),
        }
    }
    fn start(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => s.start(),
            Self::Resampled(s) => s.start(),
        }
    }
    fn stop(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => s.stop(),
            Self::Resampled(s) => s.stop(),
        }
    }
    fn finish_input(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => s.finish_input(),
            Self::Resampled(s) => s.finish_input(),
        }
    }
    fn discard_buffered(&mut self) -> Result<Option<u64>> {
        match self {
            Self::Direct(s) => s.discard_buffered(),
            Self::Resampled(s) => s.discard_buffered(),
        }
    }
}

pub fn open(client: &TciClient, engine_rate: u32) -> Result<(TciInput, TciOutput)> {
    let rate = client
        .audio_rate()
        .ok_or_else(|| anyhow::anyhow!("TCI audio was not negotiated"))?;
    let input = TciSource(
        client
            .rx_audio()
            .ok_or_else(|| anyhow::anyhow!("TCI receive audio is already open"))?,
    );
    let output = TciSink(
        client
            .tx_audio()
            .ok_or_else(|| anyhow::anyhow!("TCI transmit audio is already open"))?,
    );
    if rate == engine_rate {
        Ok((TciInput::Direct(input), TciOutput::Direct(output)))
    } else {
        Ok((
            TciInput::Resampled(Box::new(ResamplingSource::new(input, engine_rate)?)),
            TciOutput::Resampled(Box::new(ResamplingSink::new(output, engine_rate)?)),
        ))
    }
}

pub fn device_label(client: &TciClient) -> String {
    format!("TCI {}", client.address())
}
