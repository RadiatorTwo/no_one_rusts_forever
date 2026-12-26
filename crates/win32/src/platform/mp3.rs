//! MPEG audio (MP3, also layer 1 and 2) to PCM, for Miles' compressed sounds. The decoder is
//! symphonia's.

use symphonia_bundle_mp3::{MpaDecoder, MpaReader};
use symphonia_core::codecs::CodecParameters;
use symphonia_core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia_core::errors::Error;
use symphonia_core::formats::{FormatOptions, FormatReader};
use symphonia_core::io::MediaSourceStream;

/// Decoded sound: 16-bit samples, the channels interleaved.
pub struct Pcm {
    pub rate: u32,
    pub channels: u32,
    pub samples: Vec<i16>,
}

/// The whole stream; None if it holds no MPEG audio. A broken frame is left out.
pub fn decode(data: &[u8]) -> Option<Pcm> {
    let source = std::io::Cursor::new(data.to_vec());
    let stream = MediaSourceStream::new(Box::new(source), Default::default());
    let mut reader = MpaReader::try_new(stream, FormatOptions::default()).ok()?;
    let params = match reader.tracks().first()?.codec_params.as_ref()? {
        CodecParameters::Audio(a) => a.clone(),
        _ => return None,
    };
    let mut decoder = MpaDecoder::try_new(&params, &AudioDecoderOptions::default()).ok()?;
    let mut out = Pcm {
        rate: 0,
        channels: 0,
        samples: Vec::new(),
    };
    let mut frame: Vec<i16> = Vec::new();
    while let Ok(Some(packet)) = reader.next_packet() {
        let buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(Error::DecodeError(_)) => continue,
            Err(_) => break,
        };
        (out.rate, out.channels) = (buf.spec().rate(), buf.spec().channels().count() as u32);
        buf.copy_to_vec_interleaved(&mut frame);
        out.samples.extend_from_slice(&frame);
    }
    (out.rate != 0 && out.channels != 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of silence, made by hand: MPEG 1 layer 3, 128 kbit/s, 44100 Hz, stereo, all side
    /// information 0.
    #[test]
    fn silent_frames() {
        let mut frame = vec![0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        let pcm = decode(&frame.repeat(10)).unwrap();
        assert_eq!((pcm.rate, pcm.channels), (44100, 2));
        assert_eq!(pcm.samples.len(), 10 * 1152 * 2);
        assert!(pcm.samples.iter().all(|&s| s == 0));
    }

    #[test]
    fn no_mpeg_audio() {
        assert!(decode(b"RIFF....WAVE").is_none());
        assert!(decode(&[]).is_none());
    }
}
