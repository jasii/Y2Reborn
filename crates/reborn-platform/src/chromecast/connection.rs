//! The TLS connection to a receiver's port 8009.
//!
//! Bind the ephemeral TLS certificate to the receiver identity before sending URLs.
use super::proto::{take_frame, CastMessage, DecodeError};
use openssl::ssl::{ErrorCode, HandshakeError, SslConnector, SslMethod, SslStream, SslVerifyMode};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// How long a connect, a handshake or a write may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const READ_CHUNK: usize = 16 * 1024;

/// Why a connection or a message failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The receiver could not be reached or the socket failed.
    Io(String),
    /// TLS failed.
    Tls(String),
    /// The receiver sent something that is not a Cast message.
    Protocol(&'static str),
    /// The receiver closed the connection.
    Closed,
}

impl Error {
    pub fn text(&self) -> String {
        match self {
            Error::Io(text) => format!("network: {text}"),
            Error::Tls(text) => format!("TLS: {text}"),
            Error::Protocol(text) => (*text).to_owned(),
            Error::Closed => "connection closed".to_owned(),
        }
    }
}

impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Error {
        Error::Protocol(error.text())
    }
}

/// A TLS stream that reads and writes whole Cast messages.
pub struct Connection {
    stream: SslStream<TcpStream>,
    buffer: Vec<u8>,
}

impl Connection {
    /// Connect to `address` and finish the handshake.
    pub fn open(address: SocketAddr, deadline: Option<Instant>) -> Result<Connection, Error> {
        // A receiver can accept TCP and then stall before it answers the TLS handshake.
        let remaining = || match deadline {
            Some(end) => end
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .map(|left| left.min(CONNECT_TIMEOUT))
                .ok_or_else(|| Error::Io("reconnect deadline expired".into())),
            None => Ok(CONNECT_TIMEOUT),
        };
        let tcp = TcpStream::connect_timeout(&address, remaining()?)
            .map_err(|e| Error::Io(e.to_string()))?;
        let io = |e: io::Error| Error::Io(e.to_string());
        tcp.set_nodelay(true).map_err(io)?;
        let mut builder = SslConnector::builder(SslMethod::tls_client())
            .map_err(|e| Error::Tls(e.to_string()))?;
        builder.set_verify(SslVerifyMode::NONE);
        let connector = builder.build();
        let mut config = connector
            .configure()
            .map_err(|e| Error::Tls(e.to_string()))?;
        config.set_use_server_name_indication(false);
        config.set_verify_hostname(false);
        let handshake = remaining()?;
        tcp.set_read_timeout(Some(handshake)).map_err(io)?;
        tcp.set_write_timeout(Some(handshake)).map_err(io)?;
        let stream = config.connect("receiver", tcp).map_err(|e| match e {
            HandshakeError::SetupFailure(stack) => Error::Tls(stack.to_string()),
            HandshakeError::Failure(mid) => Error::Tls(mid.error().to_string()),
            HandshakeError::WouldBlock(_) => Error::Tls("handshake timed out".into()),
        })?;
        stream
            .get_ref()
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(io)?;
        let mut connection = Connection {
            stream,
            buffer: Vec::new(),
        };
        let peer = connection
            .stream
            .ssl()
            .peer_certificate()
            .ok_or(Error::Protocol("Missing Cast TLS certificate"))?;
        super::auth::authenticate(&mut connection, &peer, Instant::now() + remaining()?)?;
        Ok(connection)
    }

    pub fn send(&mut self, message: &CastMessage) -> Result<(), Error> {
        let frame = message.frame();
        self.stream
            .write_all(&frame)
            .and_then(|()| self.stream.flush())
            .map_err(|e| Error::Io(e.to_string()))
    }

    /// The next message, waiting at most `wait` for bytes: `Ok(None)` when none came whole.
    pub fn receive(&mut self, wait: Duration) -> Result<Option<CastMessage>, Error> {
        self.receive_with_wake(wait, None)
    }

    pub(super) fn receive_with_wake(
        &mut self,
        wait: Duration,
        wake: Option<&std::os::unix::net::UnixStream>,
    ) -> Result<Option<CastMessage>, Error> {
        if let Some(message) = take_frame(&mut self.buffer)? {
            return Ok(Some(message));
        }
        // Drain buffered frames and decrypted TLS bytes before blocking on the socket.
        if let Some(mut control) = wake.filter(|_| self.stream.ssl().pending() == 0) {
            use std::io::Read;
            use std::os::fd::AsFd;
            let fds = [control.as_fd(), self.stream.get_ref().as_fd()];
            if !crate::native::wait_readable(fds.into_iter(), wait)
                .map_err(|e| Error::Io(e.to_string()))?
            {
                return Ok(None);
            }
            match control.read(&mut [0; 256]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                _ => return Ok(None),
            }
        }
        // A partial TLS record must not delay a command until the next heartbeat.
        let wait = if wake.is_some() {
            wait.min(super::LISTEN)
        } else {
            wait
        };
        self.stream
            .get_ref()
            .set_read_timeout(Some(wait.max(Duration::from_millis(1))))
            .map_err(|e| Error::Io(e.to_string()))?;
        let mut chunk = vec![0u8; READ_CHUNK];
        match self.stream.ssl_read(&mut chunk) {
            Ok(0) => Err(Error::Closed),
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                Ok(take_frame(&mut self.buffer)?)
            }
            Err(error) => match error.code() {
                ErrorCode::WANT_READ | ErrorCode::WANT_WRITE => Ok(None),
                ErrorCode::ZERO_RETURN => Err(Error::Closed),
                _ => match error.io_error() {
                    Some(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        Ok(None)
                    }
                    Some(e) if e.kind() == io::ErrorKind::UnexpectedEof => Err(Error::Closed),
                    Some(e) => Err(Error::Io(e.to_string())),
                    None => Err(Error::Tls(error.to_string())),
                },
            },
        }
    }

    /// Say goodbye to TLS and close the socket; the connection is not used afterwards.
    pub fn close(&mut self) {
        let _ = self.stream.shutdown();
    }
}
