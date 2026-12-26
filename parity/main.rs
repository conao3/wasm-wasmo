use std::{collections::BTreeMap, env, fs, time::Duration};

use serde::Deserialize;
use serde_json::Value;
use wasmo_host::{Mock, Request, Response};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Headers = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    request: Input,
    expect: Expected,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    service: String,
    method: String,
    path: String,
    #[serde(default)]
    headers: Headers,
    body: Option<String>,
    json: Option<Value>,
}

impl Input {
    fn build(self) -> Result<Request> {
        if !self.path.starts_with('/') || self.path.contains('#') {
            return Err("expected an absolute path with optional query".into());
        }
        let body = match (self.body, self.json) {
            (Some(_), Some(_)) => return Err("choose either body or json".into()),
            (None, Some(json)) => serde_json::to_vec(&json)?,
            (text, None) => text.unwrap_or_default().into_bytes(),
        };
        let mut request = Request::aws(&self.service, self.method, self.path).body(body);
        request.headers.extend(self.headers);
        Ok(request)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    status: u16,
    #[serde(default)]
    headers: Headers,
    #[serde(default)]
    fields: BTreeMap<String, Value>,
    contains: Option<String>,
    body: Option<String>,
}

impl Expected {
    fn check(&self, response: Response) -> Result<()> {
        if response.status != self.status {
            return Err(format!(
                "expected HTTP {}, got {}: {}",
                self.status,
                response.status,
                String::from_utf8_lossy(&response.body)
            )
            .into());
        }
        for (key, value) in &self.headers {
            let actual = response.header(key);
            if actual != Some(value) {
                return Err(format!("header {key}: expected {value:?}, got {actual:?}").into());
            }
        }
        if let Some(body) = &self.body
            && body.as_bytes() != response.body
        {
            return Err(format!(
                "expected {body:?}, got {:?}",
                String::from_utf8_lossy(&response.body)
            )
            .into());
        }
        if let Some(text) = &self.contains
            && !std::str::from_utf8(&response.body)?.contains(text)
        {
            return Err(format!("body missing {text:?}").into());
        }
        if !self.fields.is_empty() {
            let json: Value = serde_json::from_slice(&response.body)?;
            for (pointer, value) in &self.fields {
                let actual = json.pointer(pointer);
                if actual != Some(value) {
                    return Err(format!("JSON {pointer}: expected {value}, got {actual:?}").into());
                }
            }
        }
        Ok(())
    }
}

fn replay(data: &str, mut send: impl FnMut(Request) -> Result<Response>) -> Result<()> {
    let cases: Vec<Case> = serde_json::from_str(data)?;
    if cases.is_empty() {
        return Err("empty corpus".into());
    }
    for case in cases {
        case.request
            .build()
            .and_then(&mut send)
            .and_then(|r| case.expect.check(r))
            .map_err(|e| format!("{}: {e}", case.name))?;
        println!("ok {}", case.name);
    }
    Ok(())
}

fn http(origin: &str) -> Result<impl FnMut(Request) -> Result<Response>> {
    let uri: ureq::http::Uri = origin.parse()?;
    if uri.scheme_str() != Some("http")
        || uri.host().is_none()
        || uri.path() != "/"
        || uri.query().is_some()
    {
        return Err("expected http://host[:port]".into());
    }
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    Ok(move |request: Request| {
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(format!("{}{}", origin.trim_end_matches('/'), request.url));
        for (k, v) in request.headers {
            builder = builder.header(k, v);
        }
        let mut res = agent.run(builder.body(request.body)?)?;
        Ok(Response {
            status: res.status().as_u16(),
            headers: res
                .headers()
                .iter()
                .map(|(k, v)| Ok((k.to_string(), v.to_str()?.to_owned())))
                .collect::<Result<_>>()?,
            body: res.body_mut().read_to_vec()?,
        })
    })
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let file = args.next().ok_or("usage: parity FILE [http://host:port]")?;
    let data = fs::read_to_string(file)?;
    let target = args.next();
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    if let Some(origin) = target {
        replay(&data, http(&origin)?)
    } else {
        let path = env::var_os("WASMO_WASM")
            .unwrap_or_else(|| "target/wasm32-unknown-unknown/release/wasmo_wasm.wasm".into());
        let mut mock = Mock::new(&fs::read(path)?)?;
        replay(&data, |req| Ok(mock.send(req)?))
    }
}

#[cfg(test)]
#[path = "../crates/wasmo-host/tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_against_wasm() {
        let mut mock = Mock::new(common::wasm()).unwrap();
        replay(include_str!("aws.json"), |req| Ok(mock.send(req)?)).unwrap();
    }

    #[test]
    fn checks_http_errors_and_preserves_query() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /a%20b?x=2 HTTP/1.1\r\n");
            for header in reader.lines() {
                if header.unwrap().is_empty() {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nX-Code: Missing\r\nContent-Length: 4\r\n\r\noops",
                )
                .unwrap();
        });
        let data = r#"[{
            "name":"missing",
            "request":{"service":"s3","method":"GET","path":"/a%20b?x=2"},
            "expect":{"status":404,"headers":{"x-code":"Missing"},"body":"oops"}
        }]"#;
        replay(data, http(&origin).unwrap()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn failures_name_the_case_and_missing_fields_do_not_match_null() {
        let data = r#"[{
            "name":"example",
            "request":{"service":"sts","method":"POST","path":"/"},
            "expect":{"status":200,"fields":{"/missing":null}}
        }]"#;
        let err = replay(data, |_| {
            Ok(Response {
                status: 200,
                headers: vec![],
                body: b"{}".to_vec(),
            })
        })
        .unwrap_err();
        assert!(err.to_string().contains("example: JSON /missing"));
        assert!(replay("[]", |_| unreachable!()).is_err());
        assert!(replay(&data.replace("fields", "field"), |_| unreachable!()).is_err());
    }
}
