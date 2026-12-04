//! Discover local server ports from PTY output without a background scan.

const HOSTS: [&[u8]; 4] = [b"localhost:", b"127.0.0.1:", b"0.0.0.0:", b"[::1]:"];
pub(crate) const TAIL: usize = 32;

#[derive(Default)]
pub(crate) struct Scanner {
    tail: Vec<u8>,
}

impl Scanner {
    pub(crate) fn finish(tail: &[u8]) -> Vec<u16> {
        let mut scanner = Self { tail: tail.into() };
        scanner.feed(b" ")
    }

    pub(crate) fn feed(&mut self, chunk: &[u8]) -> Vec<u16> {
        let previous = self.tail.len();
        self.tail.extend_from_slice(chunk);
        let mut ports = Vec::new();
        for start in 0..self.tail.len() {
            let candidate = &self.tail[start..];
            let Some(address) = candidate.strip_prefix(b"http://").or_else(|| candidate.strip_prefix(b"https://")) else {
                continue;
            };
            let Some(number) = HOSTS.iter().find_map(|host| address.strip_prefix(*host)) else {
                continue;
            };
            let digits = number.iter().take_while(|b| b.is_ascii_digit()).count();
            let Some(&end) = number.get(digits) else { continue };
            let end_at = self.tail.len() - number.len() + digits;
            if end_at < previous || digits == 0 || digits > 5 ||
                !(end.is_ascii_whitespace() || end.is_ascii_control() || b"/?#'\")],.;<>".contains(&end))
            {
                continue;
            }
            if let Ok(port @ 1..=u16::MAX) = std::str::from_utf8(&number[..digits]).unwrap().parse() {
                ports.push(port);
            }
        }
        let excess = self.tail.len().saturating_sub(TAIL);
        self.tail.drain(..excess);
        ports
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_local_ports_and_waits_for_a_split_number() {
        let mut parser = Scanner::default();
        assert!(parser.feed(b"http://localhost:3").is_empty());
        assert_eq!(parser.feed(b"000/ https://[::1]:4200 http://0.0.0.0:80\r\n"), [3000, 4200, 80]);
        assert_eq!(parser.feed(b"http://localhost.com:1 http://localhost:80000 http://localhost:80oops http://127.0.0.1:443/"), [443]);
        assert!(parser.feed(b"more").is_empty());
        assert_eq!(Scanner::finish(b"http://localhost:80/ http://localhost:9000"), [9000]);
    }
}
