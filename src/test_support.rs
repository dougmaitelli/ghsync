use crate::api::Api;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    thread,
};

struct Endpoint(SocketAddr);

impl Endpoint {
    fn bind() -> (Self, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        (Self(listener.local_addr().unwrap()), listener)
    }

    fn api(&self) -> Api {
        Api::new(&format!("http://{}", self.0), "fixture").unwrap()
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // An empty connection ends the worker even when the test unwinds.
        drop(TcpStream::connect(self.0));
    }
}

fn serve(listener: TcpListener, mut handle: impl FnMut(&str, &str, Value) -> (u16, Value)) {
    for connection in listener.incoming() {
        let mut stream = connection.unwrap();
        let mut reader = BufReader::new(&stream);
        let mut request = String::new();
        if reader.read_line(&mut request).unwrap() == 0 {
            return;
        }
        let mut words = request.split_whitespace();
        let method = words.next().unwrap();
        let path = words.next().unwrap(); // Include query parameters for pagination and revision checks.
        let mut length = 0;
        let mut header = String::new();
        loop {
            header.clear();
            reader.read_line(&mut header).unwrap();
            if header.trim().is_empty() {
                break;
            }
            if let Some((key, value)) = header.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let payload = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        let (code, response) = handle(method, path, payload);
        let bytes = serde_json::to_vec(&response).unwrap();
        write!(stream, "HTTP/1.1 {code} response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).unwrap();
        stream.write_all(&bytes).unwrap();
    }
}

pub(crate) fn with_server<T>(
    handle: impl FnMut(&str, &str, Value) -> (u16, Value) + Send,
    run: impl FnOnce(&Api) -> T,
) -> T {
    thread::scope(|scope| {
        let (endpoint, listener) = Endpoint::bind();
        scope.spawn(move || serve(listener, handle));
        // The endpoint drops and wakes the worker before the scope joins it.
        run(&endpoint.api())
    })
}

pub(crate) struct HttpServer {
    endpoint: Option<Endpoint>,
    worker: Option<thread::JoinHandle<()>>,
}

impl HttpServer {
    pub(crate) fn start(
        handle: impl FnMut(&str, &str, Value) -> (u16, Value) + Send + 'static,
    ) -> Self {
        let (endpoint, listener) = Endpoint::bind();
        Self {
            endpoint: Some(endpoint),
            worker: Some(thread::spawn(move || serve(listener, handle))),
        }
    }

    pub(crate) fn api(&self) -> Api {
        self.endpoint.as_ref().unwrap().api()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        drop(self.endpoint.take());
        if let Err(error) = self.worker.take().unwrap().join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(error);
        }
    }
}
