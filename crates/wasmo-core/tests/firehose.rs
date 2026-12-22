mod common;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::Mock;
use serde_json::json;

#[test]
fn firehose_delivers_records_to_s3_and_handles_missing_streams() {
    let mut m = Mock::new();
    let put_bucket = m.request("s3", "PUT", "/lake", Vec::new(), Vec::new());
    assert_eq!(put_bucket.status, 200);

    m.ok(
        "firehose",
        "Firehose_20150804.CreateDeliveryStream",
        json!({
            "DeliveryStreamName": "audit",
            "ExtendedS3DestinationConfiguration": {
                "BucketARN": "arn:aws:s3:::lake",
                "RoleARN": "arn:aws:iam::000000000000:role/fh",
                "Prefix": "logs/"
            }
        }),
    );

    m.ok(
        "firehose",
        "Firehose_20150804.PutRecord",
        json!({
            "DeliveryStreamName": "audit",
            "Record": { "Data": STANDARD.encode(b"line-1\n") }
        }),
    );
    let batch = m.ok(
        "firehose",
        "Firehose_20150804.PutRecordBatch",
        json!({
            "DeliveryStreamName": "audit",
            "Records": [
                { "Data": STANDARD.encode(b"line-2\n") },
                { "Data": STANDARD.encode(b"line-3\n") }
            ]
        }),
    );
    assert_eq!(batch["FailedPutCount"], 0);

    let list_s3 = m.request(
        "s3",
        "GET",
        "/lake?list-type=2&prefix=logs/",
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(list_s3.status, 200);
    let xml = String::from_utf8(list_s3.body).unwrap();
    assert!(xml.contains("<KeyCount>2</KeyCount>"), "{xml}");

    let (status, missing) = m.json(
        "firehose",
        "Firehose_20150804.DescribeDeliveryStream",
        json!({ "DeliveryStreamName": "does-not-exist" }),
    );
    assert_eq!(status, 400, "{missing}");

    let streams = m.ok(
        "firehose",
        "Firehose_20150804.ListDeliveryStreams",
        json!({ "Limit": 1000 }),
    );
    assert_eq!(streams["DeliveryStreamNames"], json!(["audit"]));
}
