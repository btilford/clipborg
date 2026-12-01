//! zwlr_data_control_v1 listener: one Selection event per clipboard change,
//! carrying the full mime-type list of the offer.

use std::io::{ErrorKind, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

use anyhow::bail;

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
};

use super::State;

impl Dispatch<ZwlrDataControlManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: <ZwlrDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // no events
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::DataOffer { id } => {
                state.offers.insert(id.id(), Vec::new());
            }
            Event::Selection { id } => {
                // replace any not-yet-processed selection; destroy the stale offer
                if let Some(old) = state.pending_selection.take() {
                    state.offers.remove(&old.id());
                    old.destroy();
                }
                state.pending_selection = id;
            }
            // never capture primary selection (mouse-select flood)
            Event::PrimarySelection { id: Some(offer) } => {
                state.offers.remove(&offer.id());
                offer.destroy();
            }
            Event::Finished => {
                state.device_finished = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ())
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some(mimes) = state.offers.get_mut(&offer.id())
        {
            mimes.push(mime_type);
        }
    }
}

/// How long a source app gets to hand over a clip before it is dropped.
///
/// The read runs on the capture loop, which is the daemon's only thread for Wayland events:
/// while it waits, no other selection, focus change or `Finished` is dispatched. A source that
/// never closes its end of the pipe would otherwise stall capture forever.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// The most a clip of each kind may weigh before it is dropped unread-to-the-end.
#[derive(Debug, Clone, Copy)]
pub struct ReadLimits {
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
}

impl ReadLimits {
    fn for_mime(self, mime: &str) -> usize {
        if mime.starts_with("image/") {
            self.max_image_bytes
        } else {
            self.max_text_bytes
        }
    }
}

/// Read the offer's content for `mime` through a pipe, bounded in size and in time.
pub fn read_offer(
    conn: &Connection,
    offer: &ZwlrDataControlOfferV1,
    mime: &str,
    limits: ReadLimits,
) -> anyhow::Result<Vec<u8>> {
    let (reader, writer) = std::io::pipe()?;
    offer.receive(mime.to_string(), writer.as_fd());
    drop(writer);
    conn.flush()?;
    let limit = limits.for_mime(mime);
    // An error, not `Ok(empty)`: the capture loop logs it with `warn!` and moves on to the next
    // selection, which is exactly "drop this clip and say so".
    match read_bounded(reader, limit, READ_TIMEOUT)? {
        Bounded::Complete(buf) => Ok(buf),
        Bounded::TooLarge => bail!("dropping {mime} clip: larger than the {limit}-byte limit"),
        Bounded::TimedOut => {
            bail!("dropping {mime} clip: source did not finish sending within {READ_TIMEOUT:?}")
        }
    }
}

/// What a bounded read ended with.
#[derive(Debug, PartialEq, Eq)]
pub enum Bounded {
    /// EOF within both bounds.
    Complete(Vec<u8>),
    /// More than `limit` bytes arrived. Nothing past `limit + 1` was read.
    TooLarge,
    /// The writer neither finished nor overflowed before the deadline.
    TimedOut,
}

/// Read `fd` to EOF, giving up past `limit` bytes or after `timeout`.
///
/// The fd is switched to non-blocking and every wait goes through `poll` with what is left of
/// the deadline, so neither a writer that never closes nor one that never stops can hold the
/// caller longer than `timeout` or make it buffer more than `limit + 1` bytes.
pub fn read_bounded(
    fd: impl AsFd + Read,
    limit: usize,
    timeout: Duration,
) -> std::io::Result<Bounded> {
    set_nonblocking(fd.as_fd())?;
    let deadline = Instant::now() + timeout;
    let raw = fd.as_fd().as_raw_fd();
    // `take(limit + 1)`: one byte past the limit is how an over-limit clip is told apart from
    // one exactly at it, and is the most this will ever hold.
    let mut src = fd.take(limit as u64 + 1);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match src.read(&mut chunk) {
            Ok(0) if buf.len() > limit => return Ok(Bounded::TooLarge),
            Ok(0) => return Ok(Bounded::Complete(buf)),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Bounded::TimedOut);
        }
        let mut pfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // Round up so a sub-millisecond remainder still waits rather than spinning at 0.
        let ms = left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd, borrowed for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != ErrorKind::Interrupted {
                return Err(e);
            }
        }
        // rc == 0 is a timeout; the deadline check above decides. POLLHUP/POLLIN both fall
        // through to the next read, which reports EOF or data.
    }
}

fn set_nonblocking(fd: BorrowedFd<'_>) -> std::io::Result<()> {
    let raw = fd.as_raw_fd();
    // SAFETY: fcntl on a borrowed, open fd; no memory involved.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const SHORT: Duration = Duration::from_millis(200);

    #[test]
    fn a_closed_pipe_reads_to_the_end() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"hello").unwrap();
        drop(writer);
        assert_eq!(
            read_bounded(reader, 5, SHORT).unwrap(),
            Bounded::Complete(b"hello".to_vec())
        );
    }

    #[test]
    fn a_writer_that_never_closes_is_abandoned_at_the_deadline() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"partial").unwrap();
        let start = Instant::now();
        assert_eq!(
            read_bounded(reader, 1024, SHORT).unwrap(),
            Bounded::TimedOut
        );
        let took = start.elapsed();
        assert!(took >= SHORT, "returned early: {took:?}");
        assert!(took < SHORT * 10, "overran the deadline: {took:?}");
        drop(writer);
    }

    #[test]
    fn an_endless_writer_is_cut_off_at_the_limit() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        // Rust ignores SIGPIPE, so once the reader is gone this write fails and the thread ends.
        let feeder = std::thread::spawn(move || {
            let block = [0u8; 8192];
            while writer.write_all(&block).is_ok() {}
        });
        let limit = 100_000;
        assert_eq!(
            read_bounded(reader, limit, Duration::from_secs(5)).unwrap(),
            Bounded::TooLarge
        );
        feeder.join().unwrap();
    }

    #[test]
    fn exactly_the_limit_is_not_too_large() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&[7u8; 10]).unwrap();
        drop(writer);
        assert_eq!(
            read_bounded(reader, 10, SHORT).unwrap(),
            Bounded::Complete(vec![7u8; 10])
        );
    }

    #[test]
    fn one_byte_over_the_limit_is_too_large() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&[7u8; 11]).unwrap();
        drop(writer);
        assert_eq!(read_bounded(reader, 10, SHORT).unwrap(), Bounded::TooLarge);
    }

    #[test]
    fn images_and_text_have_separate_limits() {
        let limits = ReadLimits {
            max_text_bytes: 1,
            max_image_bytes: 2,
        };
        assert_eq!(limits.for_mime("image/png"), 2);
        assert_eq!(limits.for_mime("text/plain;charset=utf-8"), 1);
        assert_eq!(limits.for_mime("text/uri-list"), 1);
    }
}
