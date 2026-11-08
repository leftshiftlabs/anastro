//! A terminal's input stream carries its window size in band, as xterm's
//! "resize" control sequence `ESC [ 8 ; rows ; cols t` (§14, the host agent's
//! terminal relay). [`InputFilter`] takes those out and passes the rest on.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinSize {
    pub rows: u16,
    pub cols: u16,
}

/// The sequence for a window size, as the host agent writes it.
pub fn resize_sequence(size: WinSize) -> String {
    format!("\x1b[8;{};{}t", size.rows, size.cols)
}

#[derive(Default)]
pub struct InputFilter {
    /// A sequence matched so far.
    held: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Bytes(Vec<u8>),
    Resize(WinSize),
}

const PREFIX: &[u8] = b"\x1b[8;";

impl InputFilter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Input> {
        let mut out = Vec::new();
        let mut plain = Vec::new();
        for &b in bytes {
            if self.held.is_empty() {
                if b == 0x1b {
                    self.held.push(b);
                } else {
                    plain.push(b);
                }
                continue;
            }
            self.held.push(b);
            match self.state() {
                State::Partial => {}
                State::Done(size) => {
                    self.held.clear();
                    if !plain.is_empty() {
                        out.push(Input::Bytes(std::mem::take(&mut plain)));
                    }
                    out.push(Input::Resize(size));
                }
                State::NoMatch => {
                    // Not ours: pass it on, but the byte that broke the match
                    // may start one.
                    let last = self.held.pop().expect("pushed");
                    plain.append(&mut self.held);
                    if last == 0x1b {
                        self.held.push(last);
                    } else {
                        plain.push(last);
                    }
                }
            }
        }
        // A lone ESC is a key press (vim waits on it): don't hold it back.
        if self.held == b"\x1b" {
            plain.append(&mut self.held);
        }
        if !plain.is_empty() {
            out.push(Input::Bytes(plain));
        }
        out
    }

    fn state(&self) -> State {
        let h = &self.held[..];
        if h.len() <= PREFIX.len() {
            return if PREFIX.starts_with(h) {
                State::Partial
            } else {
                State::NoMatch
            };
        }
        if !h.starts_with(PREFIX) {
            return State::NoMatch;
        }
        let rest = &h[PREFIX.len()..];
        let last = *rest.last().expect("longer than the prefix");
        let fields = || {
            let body = &rest[..rest.len() - 1];
            let mut it = body.split(|&b| b == b';');
            let rows = it.next()?;
            let cols = it.next()?;
            if it.next().is_some() {
                return None;
            }
            let num = |f: &[u8]| std::str::from_utf8(f).ok()?.parse::<u16>().ok();
            Some(WinSize {
                rows: num(rows)?,
                cols: num(cols)?,
            })
        };
        match last {
            b't' => fields().map_or(State::NoMatch, State::Done),
            b'0'..=b'9' | b';' if rest.len() <= 12 => State::Partial,
            _ => State::NoMatch,
        }
    }
}

enum State {
    Partial,
    Done(WinSize),
    NoMatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(s: &str) -> Input {
        Input::Bytes(s.as_bytes().to_vec())
    }

    #[test]
    fn takes_out_resizes() {
        let mut f = InputFilter::default();
        assert_eq!(
            f.push(b"ls\x1b[8;40;120t\r"),
            vec![
                bytes("ls"),
                Input::Resize(WinSize {
                    rows: 40,
                    cols: 120
                }),
                bytes("\r"),
            ]
        );
    }

    #[test]
    fn passes_other_sequences() {
        let mut f = InputFilter::default();
        assert_eq!(f.push(b"\x1b[A\x1b[8;x"), vec![bytes("\x1b[A\x1b[8;x")]);
        assert_eq!(f.push(b"\x1b"), vec![bytes("\x1b")]);
        assert_eq!(f.push(b"\x1b\x1b[8;1;2t"), {
            vec![bytes("\x1b"), Input::Resize(WinSize { rows: 1, cols: 2 })]
        });
        assert_eq!(f.push(b"\x1b[8;1;2;3t"), vec![bytes("\x1b[8;1;2;3t")]);
    }

    #[test]
    fn resize_split_across_reads() {
        let seq = resize_sequence(WinSize { rows: 24, cols: 80 });
        for split in 2..seq.len() {
            let mut f = InputFilter::default();
            let mut got = f.push(&seq.as_bytes()[..split]);
            got.extend(f.push(&seq.as_bytes()[split..]));
            assert_eq!(
                got,
                vec![Input::Resize(WinSize { rows: 24, cols: 80 })],
                "split at {split}"
            );
        }
    }
}
