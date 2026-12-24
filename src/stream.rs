//! Play while downloading: a background thread appends the response body to a
//! shared buffer and the decoder reads it, waiting only when it gets ahead.
//!
//! A source that can reopen a track from a byte offset (an HTTP range request, a file
//! seek) lets a seek past what's arrived start a new download there, instead of waiting
//! for the first one to get that far. Sonora seeks the same way (its `sound::ranged`).

use crate::provider::{AudioStream, Provider, Reopen, Track as ProviderTrack};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};

/// A decoding track read as its stream arrives.
pub type Track = rodio::Decoder<'static, Reader>;

/// How far past the bytes in hand a read may land and still just wait for the download:
/// further, and with a way to reopen, a fresh download starts there.
const SLACK: u64 = 512 * 1024;

/// Start downloading `track` through its source and decode its header. Blocks until the
/// first bytes arrive, so call it off the UI thread.
#[cfg(test)]
pub fn open(provider: &dyn Provider, track: &ProviderTrack) -> anyhow::Result<Track> {
    Ok(open_for_playback(provider, track)?.decoder)
}

pub struct Playback {
    pub decoder: Track,
    pub live: Option<LiveReader>,
}

pub fn open_for_playback(provider: &dyn Provider, track: &ProviderTrack) -> anyhow::Result<Playback> {
    prepare(provider.audio(track)?)
}

#[cfg(test)]
pub fn decoder(audio: AudioStream) -> anyhow::Result<Track> {
    Ok(prepare(audio)?.decoder)
}

fn prepare(audio: AudioStream) -> anyhow::Result<Playback> {
    let mut reader = start_with_mode(audio.body, audio.live);
    let live = audio.live.then(|| LiveReader(reader.shared.clone()));
    if let (Some(length), Some(reopen)) = (audio.length, audio.reopen) {
        reader.ranged = Some((length, reopen));
    }
    let builder = rodio::Decoder::builder().with_data(reader).with_hint(&audio.format);
    // Without a length rodio would seek to the end to find it, waiting for the whole download.
    let builder = match audio.length {
        Some(len) => builder.with_byte_len(len).with_seekable(true),
        None => builder.with_seekable(false),
    };
    Ok(Playback { decoder: builder.build()?, live })
}

/// Wakes the decoder even when the HTTP worker is waiting for the next segment.
pub struct LiveReader(Shared);

impl Drop for LiveReader {
    fn drop(&mut self) {
        let (state, changed) = &*self.0.0;
        state.lock().unwrap().cancelled = true;
        changed.notify_all();
    }
}

/// A run of the file's bytes, from `start`.
struct Span {
    start: u64,
    data: Vec<u8>,
}

impl Span {
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }
}

struct State {
    /// What's arrived, in runs; the last is the one being downloaded into.
    spans: Vec<Span>,
    /// Which download is current: an older one stops at its next chunk.
    generation: u64,
    /// The current download ended, and how.
    done: bool,
    cancelled: bool,
    live: bool,
    error: Option<String>,
}

#[derive(Clone)]
struct Shared(Arc<(Mutex<State>, Condvar)>);

impl Shared {
    fn new(start: u64, live: bool) -> Self {
        let state = State { spans: vec![Span { start, data: Vec::new() }], generation: 0, done: false, cancelled: false, live, error: None };
        Self(Arc::new((Mutex::new(state), Condvar::new())))
    }
}

/// Copy `body` into the current span on a new thread, while `generation` is current. It
/// stops early once every reader is gone.
fn download(shared: Shared, generation: u64, mut body: impl Read + Send + 'static) {
    std::thread::spawn(move || {
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let read = body.read(&mut chunk);
            let (state, changed) = &*shared.0;
            let mut s = state.lock().unwrap();
            while s.live && !s.cancelled && s.spans[0].data.len() >= 2 * 1024 * 1024 {
                s = changed.wait(s).unwrap();
            }
            if s.cancelled || s.generation != generation {
                return; // replaced by a download from elsewhere in the file
            }
            match read {
                Ok(0) => s.done = true,
                Ok(n) => s.spans.last_mut().expect("a span to fill").data.extend_from_slice(&chunk[..n]),
                Err(e) => (s.done, s.error) = (true, Some(e.to_string())),
            }
            let stop = s.done;
            drop(s);
            changed.notify_all();
            if stop || Arc::strong_count(&shared.0) == 1 {
                return; // finished, or skipped before it finished
            }
        }
    });
}

/// Copy `body` on a new thread, from the start of the file.
#[cfg(test)]
pub fn start(body: impl Read + Send + 'static) -> Reader {
    start_with_mode(body, false)
}

fn start_with_mode(body: impl Read + Send + 'static, live: bool) -> Reader {
    let shared = Shared::new(0, live);
    download(shared.clone(), 0, body);
    Reader { shared, pos: 0, ranged: None }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let (state, changed) = &*self.shared.0;
        state.lock().unwrap().cancelled = true;
        changed.notify_all();
    }
}

pub struct Reader {
    shared: Shared,
    pos: u64,
    /// The file's length and how to reopen it from an offset, when the source can.
    ranged: Option<(u64, Reopen)>,
}

impl Reader {
    /// A failed range may fall back to the live download only if it can reach this byte.
    fn restart(&mut self, at: u64) -> io::Result<()> {
        let Some((_, reopen)) = &self.ranged else {
            return Err(io::Error::other("missing bytes behind the current stream"));
        };
        match reopen(at) {
            Ok(body) => {
                let (state, _) = &*self.shared.0;
                let mut s = state.lock().unwrap();
                s.generation += 1;
                s.spans.push(Span { start: at, data: Vec::new() });
                (s.done, s.error) = (false, None);
                let generation = s.generation;
                drop(s);
                download(self.shared.clone(), generation, body);
                Ok(())
            }
            Err(e) => {
                let (state, _) = &*self.shared.0;
                let state = state.lock().unwrap();
                let current = state.spans.last().expect("active download");
                if at < current.start || (state.done && at >= current.end()) {
                    return Err(io::Error::other(format!("cannot reopen stream at byte {at}: {e:#}")));
                }
                self.ranged = None;
                Ok(())
            }
        }
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos = self.pos;
        loop {
            let (state, changed) = &*self.shared.0;
            let mut s = state.lock().unwrap();
            loop {
                if s.cancelled {
                    return Ok(0);
                }
                if s.live {
                    let span = &mut s.spans[0];
                    let remove = pos.saturating_sub(span.start + SLACK) as usize;
                    if remove >= SLACK as usize && remove <= span.data.len() {
                        span.data.drain(..remove);
                        span.start += remove as u64;
                        changed.notify_all();
                    }
                    if pos < span.start {
                        return Err(io::Error::other("live audio is outside the buffer"));
                    }
                }
                // In hand: any run that covers it.
                if let Some(span) = s.spans.iter().find(|span| span.start <= pos && pos < span.end()) {
                    let rest = &span.data[(pos - span.start) as usize..];
                    let n = rest.len().min(buf.len());
                    buf[..n].copy_from_slice(&rest[..n]);
                    self.pos += n as u64;
                    return Ok(n);
                }
                let current = s.spans.last().expect("a span");
                let coming = pos >= current.start && (self.ranged.is_none() || pos <= current.end() + SLACK);
                let past_end = self.ranged.as_ref().is_some_and(|(len, _)| pos >= *len);
                if past_end {
                    return Ok(0);
                }
                if coming && !s.done {
                    s = changed.wait(s).unwrap();
                    continue;
                }
                if coming {
                    if let Some(e) = &s.error {
                        return Err(io::Error::other(e.clone()));
                    }
                    if self.ranged.is_none() {
                        return Ok(0);
                    }
                    // Reopening an empty range at the same offset would loop forever.
                    if s.generation > 0 && current.start == pos && current.data.is_empty() {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty stream range"));
                    }
                }
                break;
            }
            // Too far from the download (or behind it, past what's kept): fetch from here.
            drop(s);
            self.restart(pos)?;
        }
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "seek before start");
        if matches!(to, SeekFrom::End(_)) && self.shared.0.0.lock().unwrap().live {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "live audio has no end offset"));
        }
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => self.pos.checked_add_signed(d).ok_or_else(invalid)?,
            SeekFrom::End(d) => {
                let len = match &self.ranged {
                    Some((len, _)) => *len,
                    // Otherwise the end is only known once the download has finished.
                    None => {
                        let (state, changed) = &*self.shared.0;
                        let s = changed.wait_while(state.lock().unwrap(), |s| !s.done).unwrap();
                        s.spans.last().map_or(0, Span::end)
                    }
                };
                len.checked_add_signed(d).ok_or_else(invalid)?
            }
        };
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_live_audio_wakes_a_reader_with_no_incoming_data() {
        let (input, body) = std::sync::mpsc::channel();
        let mut reader = start_with_mode(Trickle(body), true);
        let live = LiveReader(reader.shared.clone());
        let (finished, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            finished.send(reader.read(&mut [0; 1])).unwrap();
        });

        drop(live);
        assert_eq!(result.recv_timeout(std::time::Duration::from_secs(1)).unwrap().unwrap(), 0);
        drop(input);
        worker.join().unwrap();
    }
    use std::sync::mpsc;
    use std::time::Duration;

    /// A body that hands out chunks only when the test says so.
    struct Trickle(mpsc::Receiver<Vec<u8>>);

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.recv() {
                Ok(chunk) if chunk == b"boom" => Err(io::Error::other("connection reset")),
                Ok(chunk) => {
                    buf[..chunk.len()].copy_from_slice(&chunk);
                    Ok(chunk.len())
                }
                Err(_) => Ok(0),
            }
        }
    }

    #[test]
    fn reads_as_bytes_arrive_and_seeks_to_the_end_after_download() {
        let (tx, rx) = mpsc::channel();
        let mut reader = start(Trickle(rx));
        tx.send(b"hello ".to_vec()).unwrap();
        let mut buf = [0; 6];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"hello ");

        // Reading past what has arrived waits for the next chunk.
        let waiter = std::thread::spawn(move || {
            let mut rest = String::new();
            reader.read_to_string(&mut rest).unwrap();
            (reader, rest)
        });
        std::thread::sleep(Duration::from_millis(50));
        tx.send(b"world".to_vec()).unwrap();
        drop(tx);
        let (mut reader, rest) = waiter.join().unwrap();
        assert_eq!(rest, "world");

        assert_eq!(reader.seek(SeekFrom::End(-5)).unwrap(), 6);
        assert_eq!(reader.seek(SeekFrom::Current(2)).unwrap(), 8);
        assert!(reader.seek(SeekFrom::Current(-9)).is_err());
    }

    #[test]
    fn a_seek_far_ahead_reopens_there_instead_of_waiting() {
        let file: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let whole = Arc::new(file.clone());
        let opened = Arc::new(Mutex::new(Vec::new()));
        let reopen: Reopen = {
            let (whole, opened) = (whole.clone(), opened.clone());
            Arc::new(move |at| {
                opened.lock().unwrap().push(at);
                Ok(Box::new(std::io::Cursor::new(whole[at as usize..].to_vec())) as Box<dyn Read + Send>)
            })
        };
        // The first download hands out 10 bytes, then stalls for good.
        let (tx, rx) = mpsc::channel();
        tx.send(file[..10].to_vec()).unwrap();
        let mut reader = start(Trickle(rx));
        reader.ranged = Some((file.len() as u64, reopen));
        let mut head = [0; 10];
        reader.read_exact(&mut head).unwrap();
        assert_eq!(&head, &file[..10]);
        // A million bytes on: read at once from a fresh download there.
        reader.seek(SeekFrom::Start(1_000_000)).unwrap();
        let mut there = [0; 100];
        reader.read_exact(&mut there).unwrap();
        assert_eq!(&there[..], &file[1_000_000..1_000_100]);
        assert_eq!(*opened.lock().unwrap(), vec![1_000_000]);
        // The end's known without downloading it, and reading past it is the end.
        assert_eq!(reader.seek(SeekFrom::End(-4)).unwrap(), 1_999_996);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(&tail[..], &file[1_999_996..]);
        // Back to the start: still in hand, no new download.
        let downloads = opened.lock().unwrap().len();
        reader.seek(SeekFrom::Start(2)).unwrap();
        let mut again = [0; 4];
        reader.read_exact(&mut again).unwrap();
        assert_eq!(&again, &file[2..6]);
        assert_eq!(opened.lock().unwrap().len(), downloads);
        drop(tx);
    }

    #[test]
    fn bounded_ranges_continue_until_eof_and_reject_empty_responses() {
        let mut reader = start(io::Cursor::new(b"ab"));
        reader.ranged = Some((7, Arc::new(|offset| {
            let bytes: &[u8] = match offset {
                2 => b"cd",
                4 => b"ef",
                6 => b"",
                _ => panic!("unexpected offset {offset}"),
            };
            Ok(Box::new(io::Cursor::new(bytes)))
        })));
        let mut output = Vec::new();
        let error = reader.read_to_end(&mut output).unwrap_err();
        assert_eq!(output, b"abcdef");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn failed_backward_range_returns_an_error() {
        let mut reader = start(io::Cursor::new(b"ab"));
        reader.ranged = Some((1_000_002, Arc::new(|at| {
            if at == 1_000_000 { Ok(Box::new(io::Cursor::new(b"xy"))) }
            else { anyhow::bail!("simulated offline") }
        })));
        let mut two = [0; 2];
        reader.read_exact(&mut two).unwrap();
        reader.seek(SeekFrom::Start(1_000_000)).unwrap();
        reader.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"xy");
        reader.seek(SeekFrom::Start(40)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { let _ = tx.send(reader.read(&mut two)); });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(500)).expect("read stalled after reopen failed").is_err());
    }

    #[test]
    fn network_error_surfaces_after_the_good_bytes() {
        let (tx, rx) = mpsc::channel();
        let mut reader = start(Trickle(rx));
        tx.send(b"abc".to_vec()).unwrap();
        tx.send(b"boom".to_vec()).unwrap();
        let mut buf = [0; 3];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(
            reader.read(&mut buf).unwrap_err().to_string(),
            "connection reset"
        );
    }

    #[test]
    fn plays_and_seeks_opus_in_webm_and_ogg() {
        use rodio::Source;
        // The same 440 Hz tone muxed into both containers.
        for (format, data) in [
            ("webm", include_bytes!("../tests/fixtures/tone.webm").as_slice()),
            ("opus", include_bytes!("../tests/fixtures/tone.opus").as_slice()),
        ] {
            let mut decoded = decoder(AudioStream {
                length: Some(data.len() as u64),
                format: format.into(),
                body: Box::new(io::Cursor::new(data)),
                reopen: None,
                live: false,
            }).unwrap();
            assert!(decoded.by_ref().take(4800).any(|s| s.abs() > 0.01), "{format}");
            decoded.try_seek(Duration::from_millis(600)).unwrap();
            assert!(decoded.take(4800).any(|s| s.abs() > 0.01), "{format}");
        }
    }

    #[test]
    fn decodes_a_provider_stream() {
        let wav = silence_wav();
        let length = wav.len() as u64;
        let audio = AudioStream {
            length: Some(length),
            format: "wav".into(),
            body: Box::new(std::io::Cursor::new(wav)),
            reopen: None,
            live: false,
        };
        let decoded = decoder(audio).unwrap();
        assert_eq!(decoded.take(100).count(), 100);
    }

    /// A mono 16-bit 44.1 kHz WAV of 0.1 s silence.
    fn silence_wav() -> Vec<u8> {
        const RATE: u32 = 44_100;
        let data = RATE / 10 * 2;
        let mut wav = Vec::with_capacity(44 + data as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&(RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(44 + data as usize, 0);
        wav
    }
}
