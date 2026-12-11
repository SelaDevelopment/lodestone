use crate::proto::{Rd, varint_len, write_varint};
use anyhow::{Result, bail};
use bytes::{Buf, BytesMut};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use std::cell::RefCell;

thread_local! {
    static INFLATE: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    static DEFLATE: RefCell<Compress> = RefCell::new(Compress::new(Compression::default(), true));
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Largest frame the protocol allows.
const MAX_FRAME: usize = 1 << 21;
/// Largest inflated packet, the same limit as the vanilla client.
const MAX_PACKET: usize = 1 << 23;

/// Splits the next length prefixed frame off the buffer.
pub fn next_frame(buf: &mut BytesMut) -> Result<Option<BytesMut>> {
    let mut len = 0usize;
    for i in 0..3 {
        let Some(&b) = buf.get(i) else {
            return Ok(None);
        };
        len |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            if len > MAX_FRAME {
                bail!("frame too large");
            }
            if buf.len() < i + 1 + len {
                buf.reserve(i + 1 + len - buf.len());
                return Ok(None);
            }
            buf.advance(i + 1);
            return Ok(Some(buf.split_to(len)));
        }
    }
    bail!("bad frame length")
}

/// Appends one framed packet to the output buffer.
pub fn frame(out: &mut Vec<u8>, body: &[u8], threshold: Option<usize>) {
    match threshold {
        None => {
            write_varint(out, body.len() as i32);
            out.extend_from_slice(body);
        }
        Some(t) if body.len() < t => {
            write_varint(out, body.len() as i32 + 1);
            out.push(0);
            out.extend_from_slice(body);
        }
        Some(_) => DEFLATE.with(|d| {
            let mut d = d.borrow_mut();
            d.reset();
            let mut z = Vec::with_capacity(body.len() / 2 + 64);
            loop {
                let done = d.total_in() as usize;
                let st = d.compress_vec(&body[done..], &mut z, FlushCompress::Finish);
                match st {
                    Ok(Status::StreamEnd) => break,
                    Ok(_) => z.reserve(z.capacity().max(256)),
                    Err(_) => unreachable!("deflate into a vec cannot fail"),
                }
            }
            let n = body.len() as i32;
            write_varint(out, (varint_len(n) + z.len()) as i32);
            write_varint(out, n);
            out.extend_from_slice(&z);
        }),
    }
}

/// Receives packets from frames.
pub trait Sink {
    /// Sees the first bytes of a compressed packet. Returning false skips it.
    fn keep(&mut self, head: &[u8]) -> bool;
    /// Handles a whole packet.
    fn packet(&mut self, body: &[u8]) -> Result<()>;
}

/// Passes the packet inside a frame to the sink. Compressed packets are
/// inflated only when the sink keeps them, so ignored packets cost little.
pub fn dispatch(frame: &[u8], compressed: bool, sink: &mut impl Sink) -> Result<()> {
    if !compressed {
        return sink.packet(frame);
    }
    let mut r = Rd::new(frame);
    let size = r.varint()? as usize;
    if size == 0 {
        return sink.packet(r.b);
    }
    if size > MAX_PACKET {
        bail!("packet too large");
    }
    let input = r.b;
    let mut out = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let res = INFLATE.with(|d| -> Result<bool> {
        let mut d = d.borrow_mut();
        d.reset(true);
        let mut head = [0u8; 24];
        let lim = head.len().min(size);
        d.decompress(input, &mut head[..lim], FlushDecompress::None)?;
        let n = d.total_out() as usize;
        if !sink.keep(&head[..n]) {
            return Ok(false);
        }
        out.clear();
        out.reserve(size);
        out.extend_from_slice(&head[..n]);
        while out.len() < size {
            let (i0, o0) = (d.total_in(), d.total_out());
            let st = d.decompress_vec(&input[i0 as usize..], &mut out, FlushDecompress::Finish)?;
            if st == Status::StreamEnd {
                break;
            }
            if d.total_in() == i0 && d.total_out() == o0 {
                bail!("truncated compressed packet");
            }
        }
        if out.len() != size {
            bail!("inflated size mismatch");
        }
        Ok(true)
    });
    let ret = match res {
        Ok(true) => sink.packet(&out),
        Ok(false) => Ok(()),
        Err(e) => Err(e),
    };
    if out.capacity() <= 1 << 20 {
        SCRATCH.with(|s| *s.borrow_mut() = out);
    }
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Collect(Vec<Vec<u8>>, bool);

    impl Sink for Collect {
        fn keep(&mut self, _: &[u8]) -> bool {
            self.1
        }
        fn packet(&mut self, body: &[u8]) -> Result<()> {
            self.0.push(body.to_vec());
            Ok(())
        }
    }

    #[test]
    fn frame_roundtrip() {
        let small = vec![7u8; 10];
        let big: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
        let mut out = Vec::new();
        frame(&mut out, &small, Some(256));
        frame(&mut out, &big, Some(256));
        frame(&mut out, &big, None);
        let mut buf = BytesMut::from(&out[..]);
        let f1 = next_frame(&mut buf).unwrap().unwrap();
        let f2 = next_frame(&mut buf).unwrap().unwrap();
        let f3 = next_frame(&mut buf).unwrap().unwrap();
        assert!(next_frame(&mut buf).unwrap().is_none());
        let mut c = Collect(Vec::new(), true);
        dispatch(&f1, true, &mut c).unwrap();
        dispatch(&f2, true, &mut c).unwrap();
        assert_eq!(c.0, vec![small, big.clone()]);
        assert!(f2.len() < 200);
        assert_eq!(&f3[..], &big[..]);
        c.1 = false;
        dispatch(&f2, true, &mut c).unwrap();
        assert_eq!(c.0.len(), 2);
    }

    #[test]
    fn partial_frame_waits() {
        let mut out = Vec::new();
        frame(&mut out, &[1, 2, 3, 4], None);
        let mut buf = BytesMut::from(&out[..3]);
        assert!(next_frame(&mut buf).unwrap().is_none());
        buf.extend_from_slice(&out[3..]);
        assert_eq!(&next_frame(&mut buf).unwrap().unwrap()[..], &[1, 2, 3, 4]);
    }
}
