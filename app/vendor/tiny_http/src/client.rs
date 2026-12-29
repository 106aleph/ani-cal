use ascii::AsciiString;

use std::io::Error as IoError;
use std::io::Result as IoResult;
use std::io::{BufReader, BufWriter, ErrorKind, Read};

use std::net::SocketAddr;
use std::str::FromStr;

use crate::common::{HTTPVersion, Method};
use crate::util::RefinedTcpStream;
use crate::util::{SequentialReader, SequentialReaderBuilder, SequentialWriterBuilder};
use crate::Request;

/// A ClientConnection is an object that will store a socket to a client
/// and return Request objects.
pub struct ClientConnection {
    // address of the client
    remote_addr: IoResult<Option<SocketAddr>>,

    // sequence of Readers to the stream, so that the data is not read in
    //  the wrong order
    source: SequentialReaderBuilder<BufReader<RefinedTcpStream>>,

    // sequence of Writers to the stream, to avoid writing response #2 before
    //  response #1
    sink: SequentialWriterBuilder<BufWriter<RefinedTcpStream>>,

    // Reader to read the next header from
    next_header_source: SequentialReader<BufReader<RefinedTcpStream>>,

    // set to true if we know that the previous request is the last one
    no_more_requests: bool,

    // 前の要求の本文の読み残し（読み捨てるバイト数・接続を閉じる印）
    state: std::sync::Arc<crate::util::ConnState>,

    // 読み残しの確認のために先に読んだ、次の要求の最初の1バイト
    pending_byte: Option<u8>,

    // 要求の最初の1バイトが届いてから、ヘッダを読み終えるまでの期限
    header_deadline: Option<std::time::Instant>,

    // true if the connection goes through SSL
    secure: bool,
}

/// Error that can happen when reading a request.
#[derive(Debug)]
enum ReadError {
    WrongRequestLine,
    WrongHeader(HTTPVersion),
    /// the client sent an unrecognized `Expect` header
    ExpectationFailed(HTTPVersion),
    /// chunked は受け付けない（411）
    LengthRequired(HTTPVersion),
    TooManyRequests(HTTPVersion),
    ReadIoError(IoError),
}

impl ClientConnection {
    /// Creates a new `ClientConnection` that takes ownership of the `TcpStream`.
    pub fn new(
        write_socket: RefinedTcpStream,
        mut read_socket: RefinedTcpStream,
    ) -> ClientConnection {
        let remote_addr = read_socket.peer_addr();
        let secure = read_socket.secure();

        let mut source = SequentialReaderBuilder::new(BufReader::with_capacity(1024, read_socket));
        let first_header = source.next().unwrap();

        ClientConnection {
            source,
            sink: SequentialWriterBuilder::new(BufWriter::with_capacity(1024, write_socket)),
            remote_addr,
            next_header_source: first_header,
            no_more_requests: false,
            state: Default::default(),
            pending_byte: None,
            header_deadline: None,
            secure,
        }
    }

    /// true if the connection is HTTPS
    #[allow(dead_code)] // 使っていた分岐を無くした（PATCHES.md の 12）。上流との差分を小さく保つため、残しておく
    pub fn secure(&self) -> bool {
        self.secure
    }

    /// Reads the next line from self.next_header_source.
    ///
    /// Reads until `CRLF` is reached. The next read will start
    ///  at the first byte of the new line.
    fn read_next_line(&mut self) -> IoResult<AsciiString> {
        let mut buf = Vec::new();
        let mut prev_byte_was_cr = false;

        loop {
            // ヘッダの読み取り全体の期限。1バイトずつ送り続ける相手でも、いつまでも居座れないようにする
            if self.header_deadline.is_some_and(|d| std::time::Instant::now() > d) {
                return Err(IoError::new(ErrorKind::TimedOut, "the request header took too long to arrive"));
            }
            let byte = match self.pending_byte.take() {
                Some(b) => Some(Ok(b)),
                None => self.next_header_source.by_ref().bytes().next(),
            };

            let byte = match byte {
                Some(b) => b?,
                None => return Err(IoError::new(ErrorKind::ConnectionAborted, "Unexpected EOF")),
            };

            if byte == b'\n' && prev_byte_was_cr {
                buf.pop(); // removing the '\r'
                return AsciiString::from_ascii(buf)
                    .map_err(|_| IoError::new(ErrorKind::InvalidInput, "Header is not in ASCII"));
            }

            prev_byte_was_cr = byte == b'\r';

            buf.push(byte);
            if buf.len() > MAX_LINE_BYTES {
                return Err(IoError::new(ErrorKind::InvalidData, "request line or header is too long"));
            }
        }
    }

    /// Reads a request from the stream.
    /// Blocks until the header has been read.
    fn read(&mut self) -> Result<Request, ReadError> {
        self.finish_previous().map_err(ReadError::ReadIoError)?;
        // 次の要求の最初の1バイトが届いたので、ここから数える
        self.header_deadline = Some(std::time::Instant::now() + HEADER_DEADLINE);
        let (method, path, version, headers) = {
            // reading the request line
            let (method, path, version) = {
                let line = self.read_next_line().map_err(ReadError::ReadIoError)?;

                parse_request_line(
                    line.as_str().trim(), // TODO: remove this conversion
                )?
            };

            // getting all headers
            let headers = {
                let mut headers = Vec::new();
                let mut total = 0usize;
                loop {
                    let line = self.read_next_line().map_err(ReadError::ReadIoError)?;

                    if line.is_empty() {
                        break;
                    };
                    total += line.len();
                    if total > MAX_HEADER_BYTES || headers.len() >= MAX_HEADERS {
                        return Err(ReadError::ReadIoError(IoError::new(ErrorKind::InvalidData, "too many headers")));
                    }
                    headers.push(match FromStr::from_str(line.as_str().trim()) {
                        // TODO: remove this conversion
                        Ok(h) => h,
                        _ => return Err(ReadError::WrongHeader(version)),
                    });
                }

                headers
            };

            (method, path, version, headers)
        };

        self.header_deadline = None;

        // 本文を受け取る前に、クライアントごとの枠を取る（本文を少しずつ送る要求も、数に入れる）
        let peer = self.remote_addr.as_ref().ok().copied().flatten();
        let Ok(client_slot) = crate::ClientSlot::acquire(peer, &headers) else {
            return Err(ReadError::TooManyRequests(version));
        };

        // building the writer for the request
        let writer = self.sink.next().unwrap();

        // follow-up for next potential request
        let mut data_source = self.source.next().unwrap();
        std::mem::swap(&mut self.next_header_source, &mut data_source);

        // building the next reader
        let mut request = crate::request::new_request(
            self.secure,
            method,
            path,
            version.clone(),
            headers,
            *self.remote_addr.as_ref().unwrap(),
            data_source,
            writer,
            Some(self.state.clone()),
        )
        .map_err(|e| {
            use crate::request;
            match e {
                request::RequestCreationError::CreationIoError(e) => ReadError::ReadIoError(e),
                request::RequestCreationError::ExpectationFailed => {
                    ReadError::ExpectationFailed(version)
                }
                request::RequestCreationError::LengthRequired => ReadError::LengthRequired(version),
            }
        })?;

        request.client_slot = client_slot;

        // return the request
        Ok(request)
    }
}

impl Iterator for ClientConnection {
    type Item = Request;

    /// Blocks until the next Request is available.
    /// Returns None when no new Requests will come from the client.
    fn next(&mut self) -> Option<Request> {
        use crate::{Response, StatusCode};

        // the client sent a "connection: close" header in this previous request
        //  or is using HTTP 1.0, meaning that no new request will come
        if self.no_more_requests {
            return None;
        }

        loop {
            let rq = match self.read() {
                Err(ReadError::WrongRequestLine) => {
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(400));
                    response
                        .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                        .ok();
                    return None; // we don't know where the next request would start,
                                 // se we have to close
                }

                Err(ReadError::WrongHeader(ver)) => {
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(400));
                    response.raw_print(writer, ver, &[], false, None).ok();
                    return None; // we don't know where the next request would start,
                                 // se we have to close
                }

                Err(ReadError::ReadIoError(ref err)) if err.kind() == ErrorKind::TimedOut => {
                    // request timeout
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(408));
                    response
                        .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                        .ok();
                    return None; // closing the connection
                }

                Err(ReadError::ExpectationFailed(ver)) => {
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(417));
                    response.raw_print(writer, ver, &[], true, None).ok();
                    return None; // TODO: should be recoverable, but needs handling in case of body
                }

                Err(ReadError::LengthRequired(ver)) => {
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(411));
                    response.raw_print(writer, ver, &[], true, None).ok();
                    return None; // 本文は読まずに、接続を閉じる
                }

                Err(ReadError::TooManyRequests(ver)) => {
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(429));
                    response.raw_print(writer, ver, &[], true, None).ok();
                    return None; // 本文は読まずに、接続を閉じる
                }

                Err(ReadError::ReadIoError(ref err)) if err.kind() == ErrorKind::InvalidData => {
                    // 大きすぎるヘッダ・あいまいな本文の境界など。400 を返して、接続を閉じる
                    let writer = self.sink.next().unwrap();
                    let response = Response::new_empty(StatusCode(400));
                    response.raw_print(writer, HTTPVersion(1, 1), &[], false, None).ok();
                    return None;
                }

                Err(ReadError::ReadIoError(_)) => return None,

                Ok(rq) => rq,
            };

            // checking HTTP version
            if *rq.http_version() > (1, 1) {
                let writer = self.sink.next().unwrap();
                let response = Response::from_string(
                    "This server only supports HTTP versions 1.0 and 1.1".to_owned(),
                )
                .with_status_code(StatusCode(505));
                response
                    .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                    .ok();
                continue;
            }

            // updating the status of the connection
            let connection_header = rq
                .headers()
                .iter()
                .find(|h| h.field.equiv("Connection"))
                .map(|h| h.value.as_str());

            let lowercase = connection_header.map(|h| h.to_ascii_lowercase());

            match lowercase {
                Some(ref val) if val.contains("close") => self.no_more_requests = true,
                Some(ref val) if val.contains("upgrade") => self.no_more_requests = true,
                Some(ref val)
                    if !val.contains("keep-alive") && *rq.http_version() == HTTPVersion(1, 0) =>
                {
                    self.no_more_requests = true
                }
                None if *rq.http_version() == HTTPVersion(1, 0) => self.no_more_requests = true,
                _ => (),
            };

            // returning the request
            return Some(rq);
        }
    }
}

/// Parses a "HTTP/1.1" string.
fn parse_http_version(version: &str) -> Result<HTTPVersion, ReadError> {
    let (major, minor) = match version {
        "HTTP/0.9" => (0, 9),
        "HTTP/1.0" => (1, 0),
        "HTTP/1.1" => (1, 1),
        "HTTP/2.0" => (2, 0),
        "HTTP/3.0" => (3, 0),
        _ => return Err(ReadError::WrongRequestLine),
    };

    Ok(HTTPVersion(major, minor))
}

/// Parses the request line of the request.
/// eg. GET / HTTP/1.1
fn parse_request_line(line: &str) -> Result<(Method, String, HTTPVersion), ReadError> {
    let mut parts = line.split(' ');

    let method = parts.next().and_then(|w| w.parse().ok());
    let path = parts.next().map(ToOwned::to_owned);
    let version = parts.next().and_then(|w| parse_http_version(w).ok());

    method
        .and_then(|method| Some((method, path?, version?)))
        .ok_or(ReadError::WrongRequestLine)
}

#[cfg(test)]
mod test {
    #[test]
    fn test_parse_request_line() {
        let (method, path, ver) = super::parse_request_line("GET /hello HTTP/1.1").unwrap();

        assert!(method == crate::Method::Get);
        assert!(path == "/hello");
        assert!(ver == crate::common::HTTPVersion(1, 1));

        assert!(super::parse_request_line("GET /hello").is_err());
        assert!(super::parse_request_line("qsd qsd qsd").is_err());
    }
}

/// 前の要求の本文を読み残して終わったときの、読み捨ての上限（バイト数と時間）
const MAX_DRAIN_BYTES: usize = 1024 * 1024;
const MAX_DRAIN_TIME: std::time::Duration = std::time::Duration::from_secs(10);

impl ClientConnection {
    /// 次の要求を読む前に、前の要求の本文の読み残しを片付ける。
    /// ここ（接続ごとのスレッド）で行うので、要求を処理するスレッドは、遅い送信者に待たされない。
    /// 読み捨てが上限（量・時間）を超えたときは、この接続を閉じる
    fn finish_previous(&mut self) -> IoResult<()> {
        use std::sync::atomic::Ordering;
        // 前の要求が終わるまで、ここで待つ（次の要求の最初の1バイトが読める＝前の本文の読み手が手放した）
        let first = match self.next_header_source.by_ref().bytes().next() {
            Some(b) => b?,
            None => return Err(IoError::new(ErrorKind::ConnectionAborted, "Unexpected EOF")),
        };
        let remaining = self.state.drain_remaining.swap(0, Ordering::SeqCst);
        if remaining == 0 {
            self.pending_byte = Some(first);
            return Ok(());
        }
        // いま読んだ1バイトは、本文の続き
        if remaining > MAX_DRAIN_BYTES {
            return Err(IoError::new(ErrorKind::ConnectionAborted, "unread body is too large"));
        }
        let deadline = std::time::Instant::now() + MAX_DRAIN_TIME;
        let mut left = remaining - 1;
        let mut buf = [0u8; 8192];
        while left > 0 {
            if std::time::Instant::now() > deadline {
                return Err(IoError::new(ErrorKind::TimedOut, "draining the unread body took too long"));
            }
            let want = left.min(buf.len());
            match self.next_header_source.read(&mut buf[..want]) {
                Ok(0) => return Err(IoError::new(ErrorKind::ConnectionAborted, "Unexpected EOF")),
                Ok(n) => left -= n,
                Err(e) => return Err(e),
            }
        }
        // 読み捨てたあと、本当の次の要求の最初の1バイトを読む
        match self.next_header_source.by_ref().bytes().next() {
            Some(b) => self.pending_byte = Some(b?),
            None => return Err(IoError::new(ErrorKind::ConnectionAborted, "Unexpected EOF")),
        }
        Ok(())
    }
}

/// 要求行・ヘッダ1行の長さ、ヘッダ全体の大きさ、ヘッダの個数の上限（超えたら 400 で接続を閉じる）
const MAX_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_HEADERS: usize = 100;

/// 要求の最初の1バイトが届いてから、ヘッダを読み終えるまでの、合計の制限時間（超えたら 408 で閉じる）
const HEADER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
