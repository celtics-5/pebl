//! The messages between the app and the Full Drive helper: `[kind: u8][len: u32 LE][payload]`, as for the Lens
//! helper. The protocol only asks and answers: nothing in it opens, runs, moves or deletes anything. Everything read is
//! checked; anything off ends the connection.

use super::{Status, TOP};

pub const VERSION: u32 = 1;
/// Largest payload the helper accepts (a query is its longest message).
pub const MAX_TO_HELPER: u32 = 1024;
/// Largest payload the app accepts (25 results with long paths fit many times over).
pub const MAX_TO_APP: u32 = 4 << 20;
pub const MAX_QUERY: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Hello(u32),
    /// A query's number and text.
    Query(u64, String),
    /// The panel opened or closed.
    Open(bool),
    Rebuild,
    Quit,
}

/// A result; the path is UTF-16 exactly as the volume has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub score: u32,
    pub dir: bool,
    pub name: String,
    pub parent: String,
    pub path: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// The first pass is done.
    Ready,
    Status(Status),
    Results(u64, Vec<Found>),
    /// The helper cannot work (a Windows error code); it exits.
    Failed(u32),
}

fn frame(kind: u8, payload: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(kind);
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}

/// The payload length of a frame header, if it is within `max`.
pub fn length(head: [u8; 5], max: u32) -> Option<usize> {
    let n = u32::from_le_bytes([head[1], head[2], head[3], head[4]]);
    (n <= max).then_some(n as usize)
}

/// Reads fields off the front of a payload.
struct Take<'a>(&'a [u8]);

impl<'a> Take<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
    fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.bytes(n)?.to_vec()).ok()
    }
    fn end<T>(self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

fn text(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u32).to_le_bytes());
    out.extend(s.as_bytes());
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Request::Hello(v) => frame(1, v.to_le_bytes().to_vec()),
            Request::Query(generation, query) => {
                let mut cut = query.len().min(MAX_QUERY);
                while !query.is_char_boundary(cut) {
                    cut -= 1;
                }
                let mut p = generation.to_le_bytes().to_vec();
                text(&mut p, &query[..cut]);
                frame(2, p)
            }
            Request::Open(open) => frame(3, vec![u8::from(*open)]),
            Request::Rebuild => frame(4, Vec::new()),
            Request::Quit => frame(5, Vec::new()),
        }
    }

    pub fn decode(kind: u8, payload: &[u8]) -> Option<Request> {
        let mut p = Take(payload);
        let request = match kind {
            1 => Request::Hello(p.u32()?),
            2 => {
                let (generation, query) = (p.u64()?, p.text()?);
                if query.len() > MAX_QUERY {
                    return None;
                }
                Request::Query(generation, query)
            }
            3 => Request::Open(match p.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            }),
            4 => Request::Rebuild,
            5 => Request::Quit,
            _ => return None,
        };
        p.end(request)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Response::Ready => frame(1, Vec::new()),
            Response::Status(s) => {
                let mut p = Vec::new();
                for v in [s.files, s.bytes, usize::from(s.indexing), s.scanned, s.offline, s.frozen] {
                    p.extend((v as u64).to_le_bytes());
                }
                frame(2, p)
            }
            Response::Results(generation, rows) => {
                let mut p = generation.to_le_bytes().to_vec();
                p.push(rows.len().min(TOP) as u8);
                for r in rows.iter().take(TOP) {
                    p.extend(r.score.to_le_bytes());
                    p.push(u8::from(r.dir));
                    text(&mut p, &r.name);
                    text(&mut p, &r.parent);
                    p.extend((r.path.len() as u32).to_le_bytes());
                    p.extend(r.path.iter().flat_map(|u| u.to_le_bytes()));
                }
                frame(3, p)
            }
            Response::Failed(code) => frame(4, code.to_le_bytes().to_vec()),
        }
    }

    pub fn decode(kind: u8, payload: &[u8]) -> Option<Response> {
        let mut p = Take(payload);
        let response = match kind {
            1 => Response::Ready,
            2 => {
                let mut v = [0usize; 6];
                for x in &mut v {
                    *x = usize::try_from(p.u64()?).ok()?;
                }
                Response::Status(Status { files: v[0], bytes: v[1], indexing: v[2] != 0, scanned: v[3], offline: v[4], frozen: v[5] })
            }
            3 => {
                let generation = p.u64()?;
                let count = usize::from(p.u8()?);
                if count > TOP {
                    return None;
                }
                let mut rows = Vec::with_capacity(count);
                for _ in 0..count {
                    let score = p.u32()?;
                    let dir = p.u8()? != 0;
                    let (name, parent) = (p.text()?, p.text()?);
                    let units = p.u32()? as usize;
                    let path: Vec<u16> = p.bytes(units.checked_mul(2)?)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    // A path with a NUL would be cut short by the shell.
                    if path.contains(&0) {
                        return None;
                    }
                    rows.push(Found { score, dir, name, parent, path });
                }
                Response::Results(generation, rows)
            }
            4 => Response::Failed(p.u32()?),
            _ => return None,
        };
        p.end(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(frame: &[u8]) -> (u8, &[u8]) {
        let head: [u8; 5] = frame[..5].try_into().unwrap();
        assert_eq!(length(head, MAX_TO_APP), Some(frame.len() - 5));
        (frame[0], &frame[5..])
    }

    #[test]
    fn messages_round_trip() {
        for r in [Request::Hello(VERSION), Request::Query(7, "wi \u{219}".into()), Request::Open(true), Request::Rebuild, Request::Quit] {
            let bytes = r.encode();
            let (k, p) = split(&bytes);
            assert_eq!(Request::decode(k, p), Some(r));
        }
        let found = Found { score: 9, dir: true, name: "n".into(), parent: "p".into(), path: vec![67, 58, 0xd800] };
        for r in [Response::Ready, Response::Status(Status { files: 3, bytes: 4, indexing: true, scanned: 5, offline: 1, frozen: 2 }), Response::Results(8, vec![found]), Response::Failed(5)] {
            let bytes = r.encode();
            let (k, p) = split(&bytes);
            assert_eq!(Response::decode(k, p), Some(r));
        }
    }

    #[test]
    fn bad_input_is_rejected() {
        let long = "\u{e9}".repeat(200);
        let bytes = Request::Query(1, long).encode();
        assert!(bytes.len() - 5 <= MAX_TO_HELPER as usize, "cut to the limit");
        assert!(matches!(Request::decode(bytes[0], &bytes[5..]), Some(Request::Query(1, q)) if q.len() == 256));
        assert_eq!(length([2, 0, 0, 1, 0], MAX_TO_HELPER), None, "too large");
        assert_eq!(Request::decode(9, &[]), None);
        assert_eq!(Request::decode(3, &[7]), None);
        assert_eq!(Request::decode(4, &[0]), None, "trailing bytes");
        let good = Response::Results(1, vec![Found { score: 1, dir: false, name: "n".into(), parent: "p".into(), path: vec![1, 2] }]).encode();
        for cut in 5..good.len() - 1 {
            assert_eq!(Response::decode(good[0], &good[5..cut]), None, "cut at {cut}");
        }
        let nul = Response::Results(1, vec![Found { score: 1, dir: false, name: "n".into(), parent: "p".into(), path: vec![1, 0] }]).encode();
        assert_eq!(Response::decode(nul[0], &nul[5..]), None);
        let mut many = 1u64.to_le_bytes().to_vec();
        many.push(26);
        assert_eq!(Response::decode(3, &many), None);
        let mut huge = 1u64.to_le_bytes().to_vec();
        huge.push(1);
        huge.extend([0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(Response::decode(3, &huge), None, "a length past the end");
    }
}
