//! Google image search inside the island. The island process never loads WebView2: the region is downscaled and encoded
//! to JPEG here, then handed in memory (the helper's stdin pipe) to `pebl.exe --lens`, a helper process that hosts
//! Google Lens in a WebView2 composited over the open card (`native::lenshost`). The helper starts when the region
//! overlay opens, so it warms up during the drag, and exits, with every WebView2 process, when the results close.
//!
//! Wire format, both directions: `[kind: u8][len: u32 LE][payload]`.

use std::io::{self, Read, Write};

/// Long side of the uploaded image (px); Lens needs no more and the upload stays small.
pub const MAX_LONG: u32 = 1600;

/// Island -> helper.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// The region as JPEG, the web view's final rect in screen pixels, the island scale, the view's corner radius
    /// (DIPs), and the window that had focus before the island was used (0 = none) to give it back to.
    Image { jpeg: Vec<u8>, rect: (i32, i32, i32, i32), scale: f32, radius: f32, back: isize },
    /// The card has settled: the view may enter.
    Show,
    /// Keep results open when the user clicks elsewhere.
    SetPinned(bool),
    /// Close with the view's fade (the island closes behind it).
    Close,
}

/// How long the view takes to fade out; the island starts closing once it has.
pub const CLOSE_FADE_MS: f64 = 151.2;

/// Helper -> island.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// A page has painted and is entering.
    Shown,
    /// The user closed the view (Esc, a click outside, a link opened in the browser); its fade is starting.
    Closed,
    /// The search failed; the message is for the island notice.
    Error(String),
    /// The helper is gone (its pipe closed).
    Gone,
}

/// Bigger frames are garbage (the image is well under 2 MB).
const MAX_FRAME: u32 = 16 << 20;

fn frame(out: &mut impl Write, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    out.write_all(&[kind])?;
    out.write_all(&(len as u32).to_le_bytes())?;
    for part in parts {
        out.write_all(part)?;
    }
    out.flush()
}

/// `None` at a clean end of the stream.
fn read_frame(input: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    match input.read_exact(&mut head[..1]) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    input.read_exact(&mut head[1..])?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0; len as usize];
    input.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "bad frame")
}

pub fn write_cmd(out: &mut impl Write, cmd: &Cmd) -> io::Result<()> {
    match cmd {
        Cmd::Image { jpeg, rect: (x, y, w, h), scale, radius, back } => {
            let mut head = [0u8; 32];
            for (i, v) in [*x, *y, *w, *h].into_iter().enumerate() {
                head[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            head[16..20].copy_from_slice(&scale.to_le_bytes());
            head[20..28].copy_from_slice(&(*back as i64).to_le_bytes());
            head[28..32].copy_from_slice(&radius.to_le_bytes());
            frame(out, 1, &[&head, jpeg])
        }
        Cmd::Show => frame(out, 2, &[]),
        Cmd::Close => frame(out, 3, &[]),
        Cmd::SetPinned(pinned) => frame(out, 4, &[&[u8::from(*pinned)]]),
    }
}

pub fn read_cmd(input: &mut impl Read) -> io::Result<Option<Cmd>> {
    let Some((kind, mut payload)) = read_frame(input)? else { return Ok(None) };
    // Only called for kind 1 with a full 32-byte head.
    let i32_at = |i: usize| i32::from_le_bytes(payload[i..i + 4].try_into().unwrap());
    Ok(Some(match kind {
        1 if payload.len() >= 32 => {
            let rect = (i32_at(0), i32_at(4), i32_at(8), i32_at(12));
            let (scale, radius) = (f32::from_bits(i32_at(16) as u32), f32::from_bits(i32_at(28) as u32));
            let back = i64::from_le_bytes(payload[20..28].try_into().unwrap()) as isize;
            payload.drain(..32);
            Cmd::Image { jpeg: payload, rect, scale, radius, back }
        }
        2 => Cmd::Show,
        3 => Cmd::Close,
        4 if payload.as_slice() == [0] => Cmd::SetPinned(false),
        4 if payload.as_slice() == [1] => Cmd::SetPinned(true),
        _ => return Err(bad()),
    }))
}

pub fn write_reply(out: &mut impl Write, reply: &Reply) -> io::Result<()> {
    match reply {
        Reply::Shown => frame(out, 1, &[]),
        Reply::Closed => frame(out, 2, &[]),
        Reply::Error(message) => frame(out, 3, &[message.as_bytes()]),
        Reply::Gone => Ok(()), // never sent: the pipe closing says it
    }
}

pub fn read_reply(input: &mut impl Read) -> io::Result<Option<Reply>> {
    let Some((kind, payload)) = read_frame(input)? else { return Ok(None) };
    Ok(Some(match kind {
        1 => Reply::Shown,
        2 => Reply::Closed,
        3 => Reply::Error(String::from_utf8_lossy(&payload).into_owned()),
        _ => return Err(bad()),
    }))
}

/// The region as the JPEG the helper uploads.
#[cfg(target_os = "windows")]
pub fn encode(dib: &[u8]) -> Result<Vec<u8>, String> {
    crate::screenshot::encode_jpeg(dib, MAX_LONG).map(|(jpeg, _, _)| jpeg)
}

/// One search: the helper process and its pipes. Dropping it closes the helper's stdin, which makes it fade out (if
/// shown), release WebView2 and exit; nothing waits for that here.
#[cfg(target_os = "windows")]
pub struct Session {
    pid: u32,
    tx: Option<std::sync::mpsc::Sender<Cmd>>,
    _child: std::process::Child,
}

#[cfg(target_os = "windows")]
impl Session {
    /// Starts the helper. `owner` (the island window) owns the helper's window, which keeps it above the island.
    pub fn start(owner: isize, on_reply: impl Fn(Reply) + Send + 'static) -> Result<Session, String> {
        use std::{os::windows::process::CommandExt, process::{Command, Stdio}};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg("--lens")
            .arg(owner.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("No pipe to the Lens helper".into());
        };
        let (tx, rx) = std::sync::mpsc::channel::<Cmd>();
        // Writes block while the helper starts; they never block the UI thread.
        std::thread::Builder::new()
            .name("pebl-lens-out".into())
            .spawn(move || {
                for cmd in rx {
                    if write_cmd(&mut stdin, &cmd).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("pebl-lens-in".into())
            .spawn(move || {
                while let Ok(Some(reply)) = read_reply(&mut stdout) {
                    on_reply(reply);
                }
                on_reply(Reply::Gone);
            })
            .map_err(|e| e.to_string())?;
        Ok(Session { pid: child.id(), tx: Some(tx), _child: child })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_round_trip(cmd: Cmd) {
        let mut buf = Vec::new();
        write_cmd(&mut buf, &cmd).unwrap();
        let mut input = &buf[..];
        assert_eq!(read_cmd(&mut input).unwrap(), Some(cmd));
        assert_eq!(read_cmd(&mut input).unwrap(), None);
    }

    #[test]
    fn commands_round_trip() {
        cmd_round_trip(Cmd::Image { jpeg: vec![0xff, 0xd8, 1, 2, 3, 0xff, 0xd9], rect: (-1920, 4, 1008, 432), scale: 1.5, radius: 20.0, back: 0x1234_5678 });
        cmd_round_trip(Cmd::Image { jpeg: Vec::new(), rect: (0, 0, 1, 1), scale: 1.0, radius: 22.0, back: -1 });
        cmd_round_trip(Cmd::Show);
        cmd_round_trip(Cmd::Close);
        cmd_round_trip(Cmd::SetPinned(true));
        cmd_round_trip(Cmd::SetPinned(false));
    }

    #[test]
    fn replies_round_trip_in_order() {
        let mut buf = Vec::new();
        for reply in [Reply::Shown, Reply::Error("Can’t reach Google".into()), Reply::Closed] {
            write_reply(&mut buf, &reply).unwrap();
        }
        let mut input = &buf[..];
        assert_eq!(read_reply(&mut input).unwrap(), Some(Reply::Shown));
        assert_eq!(read_reply(&mut input).unwrap(), Some(Reply::Error("Can’t reach Google".into())));
        assert_eq!(read_reply(&mut input).unwrap(), Some(Reply::Closed));
        assert_eq!(read_reply(&mut input).unwrap(), None);
    }

    #[test]
    fn truncated_or_unknown_frames_are_errors() {
        let mut buf = Vec::new();
        write_cmd(&mut buf, &Cmd::Image { jpeg: vec![1; 10], rect: (1, 2, 3, 4), scale: 1.0, radius: 20.0, back: 0 }).unwrap();
        buf.truncate(buf.len() - 1);
        assert!(read_cmd(&mut &buf[..]).is_err());
        assert!(read_cmd(&mut &[9u8, 0, 0, 0, 0][..]).is_err());
        assert!(read_reply(&mut &[1u8, 0, 0][..]).is_err());
        // A short Image payload is rejected rather than read out of bounds.
        assert!(read_cmd(&mut &[1u8, 2, 0, 0, 0, 7, 7][..]).is_err());
    }

    #[test]
    fn oversized_frames_are_rejected_before_allocating() {
        let mut head = vec![1u8];
        head.extend_from_slice(&(MAX_FRAME + 1).to_le_bytes());
        assert!(read_cmd(&mut &head[..]).is_err());
    }
}
