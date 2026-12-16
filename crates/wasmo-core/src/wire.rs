use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct RequestMeta {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn from_meta(meta: RequestMeta, body: Vec<u8>) -> Self {
        let (path, query) = request_target(&meta.url);
        let headers = meta
            .headers
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        Self {
            method: meta.method,
            path: path.to_string(),
            query: query.to_string(),
            headers,
            body,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

// Split only the request-target delimiters; preserve the path and query bytes
// for protocol-specific decoding (notably S3 keys and presigned requests).
fn request_target(url: &str) -> (&str, &str) {
    let url = url.split_once('#').map_or(url, |(target, _)| target);
    let target = if url.starts_with(['/', '?']) {
        url
    } else {
        let authority_and_target = url.split_once("://").map_or(url, |(_, rest)| rest);
        authority_and_target
            .find(['/', '?'])
            .map_or("", |start| &authority_and_target[start..])
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    (if path.is_empty() { "/" } else { path }, query)
}

#[cfg(test)]
mod tests {
    use super::request_target;

    #[test]
    fn preserves_root_query_and_escaped_path() {
        for (url, expected) in [
            ("http://wasmo.local", ("/", "")),
            ("http://wasmo.local?key=a/b", ("/", "key=a/b")),
            ("http://wasmo.local?uploads#ignored", ("/", "uploads")),
            ("?key=value", ("/", "key=value")),
            ("/bucket//a%2Fb?x=%23#ignored", ("/bucket//a%2Fb", "x=%23")),
            (
                "/bucket/https://a?key=value",
                ("/bucket/https://a", "key=value"),
            ),
        ] {
            assert_eq!(request_target(url), expected, "{url}");
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ResponseMeta<'a> {
    Ready {
        status: u16,
        headers: &'a [(String, String)],
    },
    Awaiting {
        #[serde(rename = "await")]
        invocation: &'a str,
    },
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Invocation whose completion produces the real response.
    pub awaiting: Option<String>,
}

impl Response {
    pub fn new(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), content_type.to_string())],
            body,
            awaiting: None,
        }
    }

    pub fn text(status: u16, body: String) -> Self {
        Self::new(status, "text/plain", body.into_bytes())
    }

    pub fn awaiting(invocation: String) -> Self {
        Self {
            awaiting: Some(invocation),
            ..Self::default()
        }
    }

    pub fn encode_frame(&self) -> Vec<u8> {
        let meta = serde_json::to_vec(&match &self.awaiting {
            Some(invocation) => ResponseMeta::Awaiting { invocation },
            None => ResponseMeta::Ready {
                status: self.status,
                headers: &self.headers,
            },
        })
        .expect("response meta serializes");
        let mut out = Vec::with_capacity(4 + meta.len() + self.body.len());
        out.extend_from_slice(&(meta.len() as u32).to_be_bytes());
        out.extend_from_slice(&meta);
        out.extend_from_slice(&self.body);
        out
    }
}
