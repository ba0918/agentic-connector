use super::*;
use openssl::{
    asn1::Asn1Time,
    ec::{EcGroup, EcKey},
    hash::MessageDigest,
    nid::Nid,
    pkey::PKey,
    ssl::{SslAcceptor, SslConnector, SslMethod, SslStream, SslVerifyMode, SslVersion},
    x509::{X509, X509Name},
};
use std::io::{Read, Write};

pub type Channel = SslStream<TcpStream>;
#[derive(Debug)]
pub(super) struct Accepted(TcpStream, Option<Instant>);
impl Accepted {
    pub(super) fn new(stream: TcpStream, deadline: Instant) -> Self {
        Self(stream, Some(deadline))
    }
    pub(super) fn shutdown_handle(&self) -> io::Result<TcpStream> {
        self.0.try_clone()
    }
    pub(super) fn remaining(&self) -> io::Result<Option<Duration>> {
        self.1
            .map(|until| {
                until
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                    .ok_or(io::ErrorKind::TimedOut.into())
            })
            .transpose()
    }
    pub(super) fn authenticated(&mut self) -> io::Result<()> {
        self.remaining()?;
        self.1 = None;
        self.0.set_read_timeout(Some(Duration::from_secs(5)))?;
        self.0.set_write_timeout(Some(Duration::from_secs(5)))
    }
}
impl Read for Accepted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(left) = self.remaining()? {
            self.0.set_read_timeout(Some(left))?;
        }
        self.0.read(buf)
    }
}
impl Write for Accepted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.remaining()? {
            self.0.set_write_timeout(Some(left))?;
        }
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
pub(super) const LEAVE_INTERVAL: Duration = Duration::from_millis(100);

pub fn identity() -> Result<Value> {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1)?;
    let key = PKey::from_ec_key(EcKey::generate(&group)?)?;
    let mut name = X509Name::builder()?;
    name.append_entry_by_text("CN", "agentic-connector")?;
    let name = name.build();
    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    cert.set_serial_number(
        openssl::bn::BigNum::from_u32(1)?
            .to_asn1_integer()?
            .as_ref(),
    )?;
    cert.set_subject_name(&name)?;
    cert.set_issuer_name(&name)?;
    cert.set_pubkey(&key)?;
    cert.set_not_before(Asn1Time::days_from_now(0)?.as_ref())?;
    cert.set_not_after(Asn1Time::days_from_now(3650)?.as_ref())?;
    cert.sign(&key, MessageDigest::sha256())?;
    let cert = cert.build();
    Ok(
        json!({"key":String::from_utf8(key.private_key_to_pem_pkcs8()?)?,
        "cert":String::from_utf8(cert.to_pem()?)?,
        "pin":openssl::base64::encode_block(&cert.digest(MessageDigest::sha256())?)}),
    )
}

pub fn acceptor(config: &Value) -> Result<SslAcceptor> {
    let mut tls = SslAcceptor::mozilla_modern_v5(SslMethod::tls())?;
    tls.set_certificate(X509::from_pem(string(config, "cert").as_bytes())?.as_ref())?;
    let key = PKey::private_key_from_pem(string(config, "key").as_bytes())?;
    tls.set_private_key(&key)?;
    tls.check_private_key()?;
    Ok(tls.build())
}

pub fn configure(socket: &TcpStream) -> Result<()> {
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    Ok(())
}

pub fn connect(config: &Value) -> Result<Channel> {
    let addr: SocketAddr = string(config, "address").parse()?;
    let socket = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    configure(&socket)?;
    let pin = string(config, "pin").to_owned();
    let mut tls = SslConnector::builder(SslMethod::tls())?;
    tls.set_min_proto_version(Some(SslVersion::TLS1_3))?;
    // The invitation pins the exact leaf, independent of DNS and system CAs.
    tls.set_verify_callback(SslVerifyMode::PEER, move |_, ctx| {
        ctx.error_depth() == 0
            && ctx
                .current_cert()
                .and_then(|c| c.digest(MessageDigest::sha256()).ok())
                .is_some_and(|d| openssl::base64::encode_block(&d) == pin)
    });
    Ok(tls.build().connect("agentic-connector", socket)?)
}

pub fn write(s: &mut impl Write, value: &Value) -> Result<()> {
    write_frames(s, value, 4096, false)
}

// Ordinary length prefixes stay unchanged. Only authenticated batches may
// set the high bit; no partial snapshot reaches the router.
const MORE: u32 = 1 << 31;
const FRAME: usize = crate::MAX_LINE * 4;

pub(super) fn write_batch(s: &mut impl Write, value: &Value) -> Result<()> {
    write_frames(s, value, FRAME, true)
}

struct Frames<W> {
    out: W,
    bytes: Vec<u8>,
    limit: usize,
    batch: bool,
}
impl<W: Write> Frames<W> {
    fn send(&mut self, flag: u32) -> io::Result<()> {
        let header = u32::try_from(self.bytes.len()).map_err(io::Error::other)? | flag;
        self.out.write_all(&header.to_be_bytes())?;
        self.out.write_all(&self.bytes)?;
        self.bytes.clear();
        Ok(())
    }
}
impl<W: Write> Write for Frames<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Only a subsequent byte proves that a full frame is not the last one.
        if self.bytes.len() == self.limit {
            if !self.batch {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.send(MORE)?;
        }
        let n = buf.len().min(self.limit - self.bytes.len());
        self.bytes.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}
fn write_frames(s: &mut impl Write, value: &Value, limit: usize, batch: bool) -> Result<()> {
    let mut output = Frames {
        out: s,
        bytes: Vec::new(),
        limit,
        batch,
    };
    serde_json::to_writer(&mut output, value)?;
    output.send(0)?;
    Ok(())
}

#[test]
fn large_batches_keep_snapshots_and_event_order_across_frames() -> Result<()> {
    let rows: Vec<_> = (0..24)
        .map(|n| json!({"id":n,"title":"あ".repeat(10)}))
        .collect();
    for batch in [
        json!({"peers":rows,"commands":rows}),
        json!({"peers":rows,"events":rows}),
    ] {
        let mut bytes = Vec::new();
        write_frames(&mut bytes, &batch, 64, true)?;
        assert!(read(&mut bytes.as_slice(), 64).is_err());
        assert!(read_frames(&mut &bytes[..bytes.len() - 1], 64, true).is_err());
        write(&mut bytes, &json!({"peers":[]}))?;
        let mut input = bytes.as_slice();
        assert_eq!(read_frames(&mut input, 64, true)?, batch);
        assert_eq!(read_frames(&mut input, 64, true)?, json!({"peers":[]}));
        assert!(input.is_empty());
    }
    Ok(())
}

pub fn read(s: &mut impl Read, limit: usize) -> Result<Value> {
    read_frames(s, limit, false)
}

pub(super) fn read_batch(s: &mut impl Read) -> Result<Value> {
    read_frames(s, FRAME, true)
}
struct FrameReader<R> {
    input: R,
    remaining: usize,
    more: bool,
    limit: usize,
    batch: bool,
}
impl<R: Read> Read for FrameReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            if !self.more {
                return Ok(0);
            }
            let mut size = [0; 4];
            self.input.read_exact(&mut size)?;
            let header = u32::from_be_bytes(size);
            let size = (header & !MORE) as usize;
            let more = header & MORE != 0;
            if size == 0 || size > self.limit || (more && (!self.batch || size != self.limit)) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.more = more;
            self.remaining = size;
        }
        // The advertised size only limits reads into the caller's buffer.
        let n = buf.len().min(self.remaining);
        let count = self.input.read(&mut buf[..n])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.remaining -= count;
        Ok(count)
    }
}
fn read_frames(s: &mut impl Read, limit: usize, batch: bool) -> Result<Value> {
    let reader = FrameReader {
        input: s,
        remaining: 0,
        more: true,
        limit,
        batch,
    };
    Ok(serde_json::from_reader(io::BufReader::new(reader))?)
}

// Retry only the unfinished TLS operation, with the same buffer. Restarting
// the frame after a timeout would corrupt the byte stream.
struct SessionIo<'a, F> {
    socket: &'a mut Channel,
    left: F,
    checked: std::time::Instant,
    cancelled: bool,
}

impl<'a, F: FnMut() -> Result<bool>> SessionIo<'a, F> {
    fn new(socket: &'a mut Channel, left: F) -> Self {
        Self {
            socket,
            left,
            checked: Instant::now(),
            cancelled: false,
        }
    }

    fn transfer(
        &mut self,
        mut operation: impl FnMut(&mut Channel) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let start = std::time::Instant::now();
        loop {
            // Successful fragments must not restart the leave interval.
            if self.checked.elapsed() >= LEAVE_INTERVAL {
                if (self.left)().map_err(io::Error::other)? {
                    self.cancelled = true;
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                self.checked = std::time::Instant::now();
            }
            match operation(self.socket) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && start.elapsed() < Duration::from_secs(5) => {}
                result => return result,
            }
        }
    }
}

impl<F: FnMut() -> Result<bool>> Read for SessionIo<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(|s| s.read(buf))
    }
}

pub(super) fn read_session(
    socket: &mut Channel,
    left: impl FnMut() -> Result<bool>,
) -> Result<Option<Value>> {
    let mut reader = SessionIo::new(socket, left);
    let result = read_batch(&mut reader);
    if reader.cancelled {
        Ok(None)
    } else {
        result.map(Some)
    }
}

impl<F: FnMut() -> Result<bool>> Write for SessionIo<'_, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Limit each SSL_write to one TLS record even on a progressing stream.
        let chunk = &buf[..buf.len().min(16384)];
        self.transfer(|s| s.write(chunk))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(super) fn write_session(
    socket: &mut Channel,
    batch: &Value,
    left: impl FnMut() -> Result<bool>,
) -> Result<()> {
    // Abort a partial upload by dropping the session. Appending a leave
    // packet here would put its bytes inside the unfinished batch.
    write_batch(&mut SessionIo::new(socket, left), batch)
}
