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
    let bytes = serde_json::to_vec(value)?;
    s.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    s.write_all(&bytes)?;
    Ok(())
}

pub fn read(s: &mut impl Read, limit: usize) -> Result<Value> {
    read_frame(s, limit)
}

fn read_frame(s: &mut impl Read, limit: usize) -> Result<Value> {
    let mut size = [0; 4];
    s.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= limit);
    let mut bytes = vec![0; size];
    s.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

// Retry only the unfinished read. Restarting a frame after a timeout would
// treat a partial payload as the next length prefix.
struct SessionReader<'a, F> {
    socket: &'a mut Channel,
    left: F,
    checked: std::time::Instant,
    cancelled: bool,
}

impl<F: FnMut() -> Result<bool>> Read for SessionReader<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = std::time::Instant::now();
        loop {
            // Successful fragments must not restart the leave interval.
            if self.checked.elapsed() >= LEAVE_INTERVAL {
                if (self.left)().map_err(io::Error::other)? {
                    self.cancelled = true;
                    return Ok(0);
                }
                self.checked = std::time::Instant::now();
            }
            match self.socket.read(buf) {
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

pub(super) fn read_session(
    socket: &mut Channel,
    left: impl FnMut() -> Result<bool>,
) -> Result<Option<Value>> {
    let mut reader = SessionReader {
        socket,
        left,
        checked: std::time::Instant::now(),
        cancelled: false,
    };
    let result = read_frame(&mut reader, crate::MAX_LINE * 4);
    if reader.cancelled {
        Ok(None)
    } else {
        result.map(Some)
    }
}
