//! An incremental Server-Sent Events parser: the gateway passes provider
//! streams through untouched and reads the events alongside, for usage and
//! for whether the stream completed.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Event {
    /// The `event:` field; empty when the stream names none.
    pub event: String,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct Parser {
    /// `: anastro-…` comment lines, without the `: `. Clients ignore comments,
    /// so the agents sidecar reports to the gateway in them.
    pub comments: Vec<String>,
    buf: Vec<u8>,
    event: String,
    data: Vec<String>,
}

impl Parser {
    /// Feed a chunk; returns the events it completes.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Event> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() || !self.event.is_empty() {
                    out.push(Event {
                        event: std::mem::take(&mut self.event),
                        data: std::mem::take(&mut self.data).join("\n"),
                    });
                }
                continue;
            }
            if let Some(comment) = line.strip_prefix(':') {
                let comment = comment.trim_start();
                if comment.starts_with("anastro-") {
                    self.comments.push(comment.to_owned());
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => self.event = value.to_owned(),
                "data" => self.data.push(value.to_owned()),
                _ => {}
            }
        }
        out
    }
}

/// One event, encoded.
pub fn encode(event: &str, data: &str) -> String {
    let mut out = String::new();
    if !event.is_empty() {
        out += &format!("event: {event}\n");
    }
    for line in data.split('\n') {
        out += &format!("data: {line}\n");
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_across_chunks() {
        let mut p = Parser::default();
        let stream = b": comment\r\n: anastro-x {}\nevent: response.created\r\ndata: {\"a\":1}\r\n\r\ndata: one\ndata: two\n\ndata: [DONE]\n\n";
        let mut events = Vec::new();
        for chunk in stream.chunks(5) {
            events.extend(p.feed(chunk));
        }
        assert_eq!(
            events,
            [
                Event {
                    event: "response.created".into(),
                    data: "{\"a\":1}".into()
                },
                Event {
                    event: String::new(),
                    data: "one\ntwo".into()
                },
                Event {
                    event: String::new(),
                    data: "[DONE]".into()
                },
            ]
        );
        assert_eq!(p.comments, ["anastro-x {}"]);
        assert_eq!(
            Parser::default().feed(encode("error", "x\ny").as_bytes()),
            [Event {
                event: "error".into(),
                data: "x\ny".into()
            }]
        );
    }
}
