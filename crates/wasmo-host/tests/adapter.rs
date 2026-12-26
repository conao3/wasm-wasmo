mod common;

use wasmo_host::{Mock, Request};

#[test]
fn independent_stores_binary_objects_and_lifecycle() {
    assert!(Mock::new(b"invalid").is_err());
    let mut a = Mock::new(common::wasm()).unwrap();
    let mut b = Mock::new(common::wasm()).unwrap();
    let bucket = "/test-bucket";
    let key = "/test-bucket/a%2Fb";
    let get = Request::aws("s3", "GET", key);
    a.set_time(1700000000000).unwrap();
    a.advance(86400000).unwrap();
    assert_eq!(
        a.send(Request::aws("s3", "PUT", bucket)).unwrap().status,
        200
    );
    let bytes = vec![0xff, 0, 128, 1];
    assert_eq!(
        a.send(Request::aws("s3", "PUT", key).body(bytes.clone()))
            .unwrap()
            .status,
        200
    );
    let response = a.send(get.clone()).unwrap();
    assert_eq!(response.body, bytes);
    assert!(
        response
            .header("Last-Modified")
            .unwrap()
            .contains("15 Nov 2023")
    );
    assert_eq!(b.send(get.clone()).unwrap().status, 404);
    a.reset().unwrap();
    assert_eq!(a.send(get.clone()).unwrap().status, 404);
    a.close();
    assert!(a.advance(1).is_err());
    assert!(a.set_time(0).is_err());
    assert!(a.reset().is_err());
    assert!(a.send(get).is_err());
}

#[test]
fn lambda_callbacks_can_reenter_and_fail() {
    let mut mock = Mock::new(common::wasm()).unwrap();
    let create = Request::aws("lambda", "POST", "/2015-03-31/functions").body(
        serde_json::json!({
            "FunctionName": "echo",
            "Timeout": 60,
            "Runtime": "nodejs20.x",
            "Role": "arn:aws:iam::000000000000:role/r",
            "Handler": "index.handler",
            "Code": {"ZipFile": "UEs="}
        })
        .to_string(),
    );
    let invoke =
        Request::aws("lambda", "POST", "/2015-03-31/functions/echo/invocations").body("{}");
    assert_eq!(mock.send(create.clone()).unwrap().status, 201);
    assert!(
        mock.send(invoke.clone())
            .unwrap()
            .header("x-amz-function-error")
            .is_some()
    );
    mock.register_function("echo", |_, _| panic!("test assertion"))
        .unwrap();
    assert!(
        mock.send(invoke.clone())
            .unwrap()
            .header("x-amz-function-error")
            .is_some()
    );
    mock.register_function("echo", |mock, event| {
        assert!(!event.remaining().is_zero());
        assert_eq!(
            mock.send(Request::aws("s3", "GET", "/")).unwrap().status,
            200
        );
        Ok(event.payload.clone())
    })
    .unwrap();
    mock.reset().unwrap();
    assert_eq!(mock.send(create).unwrap().status, 201);
    assert_eq!(mock.send(invoke.clone()).unwrap().body, b"{}");
    mock.register_function("echo", |mock, _| {
        mock.reset().unwrap();
        Ok(vec![])
    })
    .unwrap();
    assert_eq!(
        mock.send(invoke).unwrap_err().to_string(),
        "reset during invocation"
    );
}

#[test]
fn trap_poisons_only_the_current_store() {
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (func (export "wasmo_alloc") (param i32) (result i32) i32.const 16)
        (func (export "wasmo_free") (param i32 i32))
        (func (export "wasmo_handle") (param i32 i32 i32 i32) (result i64) unreachable)
        (func (export "wasmo_complete") (param i32 i32 i32 i32) (result i64) i64.const 0)
    )"#,
    )
    .unwrap();
    let mut mock = Mock::new(&wasm).unwrap();
    let req = Request::new("GET", "/");
    assert!(mock.send(req.clone()).unwrap_err().as_trap_code().is_some());
    assert!(
        mock.send(req.clone())
            .unwrap_err()
            .to_string()
            .contains("poisoned")
    );
    mock.reset().unwrap();
    assert!(mock.send(req).unwrap_err().as_trap_code().is_some());
}

#[test]
fn part_number_markers_beyond_32_bits_end_the_listing() {
    let mut mock = Mock::new(common::wasm()).unwrap();
    let mut send = |req: Request| {
        let res = mock.send(req).unwrap();
        let body = String::from_utf8(res.body.clone()).unwrap();
        assert_eq!(res.status, 200, "{body}");
        (res, body)
    };
    send(Request::aws("s3", "PUT", "/markers"));
    let (_, init) = send(Request::aws("s3", "POST", "/markers/key?uploads"));
    let id = init
        .split_once("<UploadId>")
        .and_then(|(_, rest)| rest.split_once("</UploadId>"))
        .unwrap()
        .0;
    let mut manifest = String::new();
    for (n, body) in [(1, vec![b'a'; 5 * 1024 * 1024]), (2, b"tail".to_vec())] {
        let path = format!("/markers/key?partNumber={n}&uploadId={id}");
        let (res, _) = send(Request::aws("s3", "PUT", &path).body(body));
        let etag = res.header("ETag").unwrap();
        manifest += &format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>");
    }
    for marker in [4_294_967_295u64, 4_294_967_296, 4_294_967_297] {
        let path = format!("/markers/key?uploadId={id}&part-number-marker={marker}");
        let (_, body) = send(Request::aws("s3", "GET", &path));
        assert!(!body.contains("<Part>"), "{marker}: {body}");
    }
    send(
        Request::aws("s3", "POST", format!("/markers/key?uploadId={id}")).body(format!(
            "<CompleteMultipartUpload>{manifest}</CompleteMultipartUpload>"
        )),
    );
    let attributes = Request::aws("s3", "GET", "/markers/key?attributes")
        .header("x-amz-object-attributes", "ObjectParts");
    for (marker, count) in [("1", 1), ("4294967296", 0), ("4294967297", 0)] {
        let req = attributes
            .clone()
            .header("x-amz-part-number-marker", marker);
        let (_, body) = send(req);
        assert_eq!(body.matches("<Part>").count(), count, "{marker}: {body}");
    }
}
