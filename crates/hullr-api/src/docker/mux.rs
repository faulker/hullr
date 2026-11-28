//! Docker's stdcopy framing for non-tty attach, exec and logs streams:
//! an 8-byte header `[stream, 0, 0, 0, len u32 BE]`, then `len` bytes.
//! Stream ids: 0 stdin, 1 stdout, 2 stderr. With a tty the stream is raw.

pub const STDOUT: u8 = 1;
pub const STDERR: u8 = 2;

pub const MUX_TYPE: &str = "application/vnd.docker.multiplexed-stream";
pub const RAW_TYPE: &str = "application/vnd.docker.raw-stream";

/// Encode `data` for `stream`: framed when `muxed`, raw otherwise.
pub fn encode(stream: u8, data: &[u8], muxed: bool) -> Vec<u8> {
    if !muxed {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&[stream, 0, 0, 0]);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// Split a muxed byte buffer back into `(stream, data)` frames. Used by
/// tests; a trailing partial frame is ignored.
pub fn decode(mut b: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    while b.len() >= 8 {
        let len = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as usize;
        if b.len() < 8 + len {
            break;
        }
        out.push((b[0], b[8..8 + len].to_vec()));
        b = &b[8 + len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut b = encode(STDOUT, b"hi\n", true);
        b.extend(encode(STDERR, b"oops", true));
        assert_eq!(&b[..8], &[1, 0, 0, 0, 0, 0, 0, 3]);
        assert_eq!(decode(&b), vec![(1, b"hi\n".to_vec()), (2, b"oops".to_vec())]);
        assert_eq!(encode(STDOUT, b"raw", false), b"raw");
    }
}
