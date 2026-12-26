mod common;

use wasmo_core::Emulator;
use wasmo_core::env::FixedEnv;
use wasmo_core::wire::{Request, RequestMeta, Response};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=x";

fn emulator() -> Emulator<FixedEnv> {
    Emulator::new(FixedEnv {
        now_ms: 1_700_000_000_000.0,
        seed: 7,
    })
}

fn send(
    emu: &mut Emulator<FixedEnv>,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    let host = url
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or_default();
    let mut all = vec![
        ("host".to_string(), host.to_string()),
        ("authorization".to_string(), AUTH.to_string()),
    ];
    all.extend(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    emu.handle(&Request::from_meta(
        RequestMeta {
            method: method.into(),
            url: url.into(),
            headers: all,
        },
        body.to_vec(),
    ))
}

fn header<'a>(res: &'a Response, name: &str) -> Option<&'a str> {
    res.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn text(res: &Response) -> String {
    String::from_utf8_lossy(&res.body).into_owned()
}

#[test]
fn aws_chunked_put_with_trailing_checksum() {
    let mut emu = emulator();
    assert_eq!(
        send(&mut emu, "PUT", "http://wasmo.local/chunks", &[], b"").status,
        200
    );
    let chunked = [
        ("content-encoding", "aws-chunked"),
        ("x-amz-content-sha256", "STREAMING-UNSIGNED-PAYLOAD-TRAILER"),
        ("x-amz-decoded-content-length", "11"),
        ("x-amz-trailer", "x-amz-checksum-crc32"),
        ("x-amz-sdk-checksum-algorithm", "CRC32"),
    ];
    let body = b"6\r\nhello \r\n5\r\nworld\r\n0\r\nx-amz-checksum-crc32:DUoRhQ==\r\n\r\n";
    let put = send(
        &mut emu,
        "PUT",
        "http://chunks.wasmo.local/greeting.txt",
        &chunked,
        body,
    );
    assert_eq!(put.status, 200, "{}", text(&put));
    assert_eq!(header(&put, "x-amz-checksum-crc32"), Some("DUoRhQ=="));

    let get = send(
        &mut emu,
        "GET",
        "http://wasmo.local/chunks/greeting.txt",
        &[("x-amz-checksum-mode", "ENABLED")],
        b"",
    );
    assert_eq!(get.status, 200);
    assert_eq!(get.body, b"hello world");
    assert_eq!(header(&get, "x-amz-checksum-crc32"), Some("DUoRhQ=="));
    assert_eq!(header(&get, "content-encoding"), None);
    assert_eq!(header(&get, "content-length"), Some("11"));

    let bad = b"b\r\nhello world\r\n0\r\nx-amz-checksum-crc32:AAAAAA==\r\n\r\n";
    let rejected = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/chunks/bad.txt",
        &chunked,
        bad,
    );
    assert_eq!(rejected.status, 400);
    assert!(text(&rejected).contains("<Code>BadDigest</Code>"));

    let truncated = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/chunks/t.txt",
        &chunked,
        b"ff\r\nshort",
    );
    assert_eq!(truncated.status, 400);
    assert!(text(&truncated).contains("<Code>IncompleteBody</Code>"));
}

#[test]
fn errors_use_the_unwrapped_s3_document() {
    let mut emu = emulator();
    let res = send(&mut emu, "GET", "http://wasmo.local/missing/key", &[], b"");
    assert_eq!(res.status, 404);
    let body = text(&res);
    assert!(
        body.starts_with("<Error><Code>NoSuchBucket</Code>"),
        "{body}"
    );
    assert!(body.contains("<BucketName>missing</BucketName>"), "{body}");
    assert!(body.contains("<RequestId>"), "{body}");
}

#[test]
fn head_and_not_modified_have_no_body() {
    let mut emu = emulator();
    send(&mut emu, "PUT", "http://wasmo.local/heads", &[], b"");
    let put = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/heads/k",
        &[],
        b"abcdef",
    );
    let etag = header(&put, "etag").unwrap().to_string();
    let head = send(&mut emu, "HEAD", "http://wasmo.local/heads/k", &[], b"");
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    let lengths: Vec<_> = head
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .collect();
    assert_eq!(lengths.len(), 1);
    assert_eq!(lengths[0].1, "6");
    let missing = send(&mut emu, "HEAD", "http://wasmo.local/heads/none", &[], b"");
    assert_eq!(missing.status, 404);
    assert!(missing.body.is_empty());
    let cached = send(
        &mut emu,
        "GET",
        "http://wasmo.local/heads/k",
        &[("if-none-match", &etag)],
        b"",
    );
    assert_eq!(cached.status, 304);
    assert!(cached.body.is_empty());
    let partial = send(
        &mut emu,
        "GET",
        "http://wasmo.local/heads/k",
        &[("range", "bytes=1-2")],
        b"",
    );
    assert_eq!(partial.status, 206);
    assert_eq!(partial.body, b"bc");
    assert_eq!(header(&partial, "content-range"), Some("bytes 1-2/6"));
}

#[test]
fn bucket_location_is_a_bare_document() {
    let mut emu = emulator();
    send(&mut emu, "PUT", "http://wasmo.local/loc", &[], b"");
    let res = send(
        &mut emu,
        "GET",
        "http://loc.wasmo.local/?location",
        &[],
        b"",
    );
    assert_eq!(res.status, 200);
    assert_eq!(
        text(&res),
        "<LocationConstraint xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"></LocationConstraint>"
    );
}

#[test]
fn s3_scoped_restapis_path_is_not_hijacked_by_execute_api() {
    let mut emu = emulator();
    assert_eq!(
        send(&mut emu, "PUT", "http://wasmo.local/restapis", &[], b"").status,
        200
    );
    let put = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/restapis/a/b/_user_request_/k",
        &[],
        b"payload-in-s3",
    );
    assert_eq!(put.status, 200, "{}", text(&put));
    let get = send(
        &mut emu,
        "GET",
        "http://wasmo.local/restapis/a/b/_user_request_/k",
        &[],
        b"",
    );
    assert_eq!(get.status, 200);
    assert_eq!(get.body, b"payload-in-s3");

    let bad_target = emu.handle(&Request::from_meta(
        RequestMeta {
            method: "POST".into(),
            url: "http://wasmo.local/".into(),
            headers: vec![
                ("host".into(), "wasmo.local".into()),
                (
                    "authorization".into(),
                    "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/dynamodb/aws4_request, SignedHeaders=host, Signature=x".into(),
                ),
                ("content-type".into(), "application/x-amz-json-1.0".into()),
                ("x-amz-target".into(), "WrongPrefix_20990101.ListTables".into()),
            ],
        },
        b"{}".to_vec(),
    ));
    assert_eq!(bad_target.status, 400);
    let err: serde_json::Value = serde_json::from_slice(&bad_target.body).unwrap();
    assert_eq!(err["__type"], "UnknownOperationException");
}

#[test]
fn fanout_delivers_beyond_hop_limit_while_cyclic_forwarding_terminates() {
    use serde_json::json;

    let mut m = common::Mock::new();
    let create_topic = m.query("sns", &[("Action", "CreateTopic"), ("Name", "wide")]);
    let topic_arn = common::xml_text(&create_topic, "TopicArn");
    let mut urls = Vec::with_capacity(300);
    for i in 0..300 {
        let (url, arn) = m.queue(&format!("q-{i}"));
        m.query(
            "sns",
            &[
                ("Action", "Subscribe"),
                ("TopicArn", &topic_arn),
                ("Protocol", "sqs"),
                ("Endpoint", &arn),
            ],
        );
        urls.push(url);
    }
    m.query(
        "sns",
        &[
            ("Action", "Publish"),
            ("TopicArn", &topic_arn),
            ("Message", "broadcast"),
        ],
    );
    for (i, url) in urls.iter().enumerate() {
        let msgs = m.receive(url);
        assert_eq!(msgs.len(), 1, "queue {i} missed fan-out delivery");
    }

    let b1 = m.ok(
        "events",
        "AWSEvents.CreateEventBus",
        json!({ "Name": "bus-a" }),
    )["EventBusArn"]
        .as_str()
        .unwrap()
        .to_string();
    let b2 = m.ok(
        "events",
        "AWSEvents.CreateEventBus",
        json!({ "Name": "bus-b" }),
    )["EventBusArn"]
        .as_str()
        .unwrap()
        .to_string();
    for (bus, target) in [("bus-a", &b2), ("bus-b", &b1)] {
        m.ok(
            "events",
            "AWSEvents.PutRule",
            json!({
                "Name": "loop",
                "EventBusName": bus,
                "EventPattern": json!({ "source": ["loop.test"] }).to_string(),
            }),
        );
        m.ok(
            "events",
            "AWSEvents.PutTargets",
            json!({
                "Rule": "loop",
                "EventBusName": bus,
                "Targets": [{ "Id": "next", "Arn": target }],
            }),
        );
    }
    let out = m.ok(
        "events",
        "AWSEvents.PutEvents",
        json!({
            "Entries": [{
                "EventBusName": "bus-a",
                "Source": "loop.test",
                "DetailType": "ping",
                "Detail": "{}",
            }]
        }),
    );
    assert_eq!(out["FailedEntryCount"], 0);
}

#[test]
fn multipart_part_numbers_empty_part_get_and_version_common_prefixes() {
    let mut emu = emulator();
    assert_eq!(
        send(&mut emu, "PUT", "http://wasmo.local/parts", &[], b"").status,
        200
    );
    let init = send(
        &mut emu,
        "POST",
        "http://wasmo.local/parts/multi?uploads",
        &[],
        b"",
    );
    assert_eq!(init.status, 200);
    let uid = common::xml_text(&text(&init), "UploadId");

    let big = vec![b'a'; 5 * 1024 * 1024];
    let p1 = send(
        &mut emu,
        "PUT",
        &format!("http://wasmo.local/parts/multi?partNumber=1&uploadId={uid}"),
        &[],
        &big,
    );
    assert_eq!(p1.status, 200);
    let e1 = header(&p1, "etag").unwrap().to_string();

    let p2 = send(
        &mut emu,
        "PUT",
        &format!("http://wasmo.local/parts/multi?partNumber=2&uploadId={uid}"),
        &[],
        b"",
    );
    assert_eq!(p2.status, 200);
    let e2 = header(&p2, "etag").unwrap().to_string();

    let trunc = send(
        &mut emu,
        "POST",
        &format!("http://wasmo.local/parts/multi?uploadId={uid}"),
        &[],
        format!(
            "<CompleteMultipartUpload><Part><PartNumber>4294967297</PartNumber><ETag>{e1}</ETag></Part></CompleteMultipartUpload>"
        )
        .as_bytes(),
    );
    assert_eq!(trunc.status, 400, "{}", text(&trunc));
    assert!(text(&trunc).contains("<Code>InvalidArgument</Code>"));

    let comp = send(
        &mut emu,
        "POST",
        &format!("http://wasmo.local/parts/multi?uploadId={uid}"),
        &[],
        format!(
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{e1}</ETag></Part><Part><PartNumber>2</PartNumber><ETag>{e2}</ETag></Part></CompleteMultipartUpload>"
        )
        .as_bytes(),
    );
    assert_eq!(comp.status, 200, "{}", text(&comp));

    let bad_part = send(
        &mut emu,
        "GET",
        "http://wasmo.local/parts/multi?partNumber=0",
        &[],
        b"",
    );
    assert_eq!(bad_part.status, 400);
    assert!(text(&bad_part).contains("<Code>InvalidArgument</Code>"));

    let empty_part = send(
        &mut emu,
        "GET",
        "http://wasmo.local/parts/multi?partNumber=2",
        &[],
        b"",
    );
    assert_eq!(empty_part.status, 200);
    assert!(empty_part.body.is_empty());
    assert_eq!(header(&empty_part, "content-length"), Some("0"));
    assert_eq!(header(&empty_part, "x-amz-mp-parts-count"), Some("2"));

    assert_eq!(
        send(
            &mut emu,
            "PUT",
            "http://wasmo.local/parts?versioning",
            &[],
            b"<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>",
        )
        .status,
        200
    );
    send(
        &mut emu,
        "PUT",
        "http://wasmo.local/parts/dir/a.txt",
        &[],
        b"1",
    );
    let v_latest = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/parts/top.txt",
        &[],
        b"2",
    );
    let vid = header(&v_latest, "x-amz-version-id").unwrap().to_string();
    send(
        &mut emu,
        "PUT",
        "http://wasmo.local/parts/z/b.txt",
        &[],
        b"3",
    );

    let page2 = send(
        &mut emu,
        "GET",
        &format!(
            "http://wasmo.local/parts?versions&delimiter=/&key-marker=top.txt&version-id-marker={vid}"
        ),
        &[],
        b"",
    );
    assert_eq!(page2.status, 200);
    let xml = text(&page2);
    assert!(!xml.contains("<Prefix>dir/</Prefix>"), "{xml}");
    assert!(xml.contains("<Prefix>z/</Prefix>"), "{xml}");
}

#[test]
fn copy_of_a_multipart_object_is_a_single_part_object() {
    let mut emu = emulator();
    send(&mut emu, "PUT", "http://wasmo.local/copies", &[], b"");
    let init = send(
        &mut emu,
        "POST",
        "http://wasmo.local/copies/multi?uploads",
        &[("x-amz-checksum-algorithm", "SHA256")],
        b"",
    );
    let uid = common::xml_text(&text(&init), "UploadId");
    let parts = [vec![b'a'; 5 * 1024 * 1024], b"tail".to_vec()];
    let mut manifest = String::new();
    for (i, part) in parts.iter().enumerate() {
        let n = i + 1;
        let res = send(
            &mut emu,
            "PUT",
            &format!("http://wasmo.local/copies/multi?partNumber={n}&uploadId={uid}"),
            &[("x-amz-sdk-checksum-algorithm", "SHA256")],
            part,
        );
        let etag = header(&res, "etag").unwrap();
        let sum = header(&res, "x-amz-checksum-sha256").unwrap();
        manifest += &format!(
            "<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag><ChecksumSHA256>{sum}</ChecksumSHA256></Part>"
        );
    }
    let done = send(
        &mut emu,
        "POST",
        &format!("http://wasmo.local/copies/multi?uploadId={uid}"),
        &[],
        format!("<CompleteMultipartUpload>{manifest}</CompleteMultipartUpload>").as_bytes(),
    );
    assert_eq!(done.status, 200, "{}", text(&done));

    let copied = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/copies/copy",
        &[("x-amz-copy-source", "copies/multi")],
        b"",
    );
    assert_eq!(copied.status, 200, "{}", text(&copied));
    let whole = parts.concat();
    send(
        &mut emu,
        "PUT",
        "http://wasmo.local/copies/plain",
        &[("x-amz-sdk-checksum-algorithm", "SHA256")],
        &whole,
    );
    let mut head = |key: &str, query: &str| {
        send(
            &mut emu,
            "HEAD",
            &format!("http://wasmo.local/copies/{key}{query}"),
            &[("x-amz-checksum-mode", "ENABLED")],
            b"",
        )
    };
    let (plain, copy) = (head("plain", ""), head("copy", ""));
    for name in ["etag", "x-amz-checksum-sha256", "x-amz-checksum-type"] {
        assert!(header(&plain, name).is_some(), "{name}");
        assert_eq!(header(&copy, name), header(&plain, name), "{name}");
    }
    let part = head("copy", "?partNumber=1");
    assert_eq!(header(&part, "x-amz-mp-parts-count"), Some("1"));
    assert_eq!(
        header(&part, "content-length"),
        Some(whole.len().to_string().as_str())
    );
    assert!(header(&head("multi", ""), "etag").unwrap().contains("-2"));
}

#[test]
fn copy_takes_object_lock_from_the_request_only() {
    let mut emu = emulator();
    send(
        &mut emu,
        "PUT",
        "http://wasmo.local/locked",
        &[("x-amz-bucket-object-lock-enabled", "true")],
        b"",
    );
    send(&mut emu, "PUT", "http://wasmo.local/unlocked", &[], b"");
    let lock = [
        ("x-amz-object-lock-mode", "COMPLIANCE"),
        (
            "x-amz-object-lock-retain-until-date",
            "2030-01-01T00:00:00Z",
        ),
    ];
    let put = send(
        &mut emu,
        "PUT",
        "http://wasmo.local/locked/source",
        &lock,
        b"x",
    );
    assert_eq!(put.status, 200, "{}", text(&put));

    for directive in ["COPY", "REPLACE"] {
        let mut headers = vec![
            ("x-amz-copy-source", "locked/source"),
            ("x-amz-metadata-directive", directive),
        ];
        let plain = send(
            &mut emu,
            "PUT",
            "http://wasmo.local/unlocked/copy",
            &headers,
            b"",
        );
        assert_eq!(plain.status, 200, "{}", text(&plain));
        let head = send(
            &mut emu,
            "HEAD",
            "http://wasmo.local/unlocked/copy",
            &[],
            b"",
        );
        assert_eq!(header(&head, "x-amz-object-lock-mode"), None);
        assert_eq!(header(&head, "x-amz-object-lock-retain-until-date"), None);

        headers.extend(lock);
        let refused = send(
            &mut emu,
            "PUT",
            "http://wasmo.local/unlocked/copy",
            &headers,
            b"",
        );
        assert_eq!(refused.status, 400, "{directive}");
        assert!(text(&refused).contains("<Code>InvalidRequest</Code>"));

        let kept = send(
            &mut emu,
            "PUT",
            "http://wasmo.local/locked/copy",
            &headers,
            b"",
        );
        assert_eq!(kept.status, 200, "{}", text(&kept));
        let head = send(&mut emu, "HEAD", "http://wasmo.local/locked/copy", &[], b"");
        assert_eq!(header(&head, "x-amz-object-lock-mode"), Some("COMPLIANCE"));
    }
}
