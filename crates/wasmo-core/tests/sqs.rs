mod common;

use common::Mock;
use serde_json::json;

#[test]
fn sqs_visibility_bounds_inflight_size_fifo_delay_and_pagination() {
    let mut m = Mock::new();
    let url = m.ok(
        "sqs",
        "AmazonSQS.CreateQueue",
        json!({
            "QueueName": "bounded",
            "Attributes": { "MaximumMessageSize": "1024" }
        }),
    )["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, too_big) = m.json(
        "sqs",
        "AmazonSQS.SendMessage",
        json!({ "QueueUrl": url, "MessageBody": "x".repeat(1025) }),
    );
    assert_eq!(status, 400, "{too_big}");

    m.ok(
        "sqs",
        "AmazonSQS.SendMessage",
        json!({ "QueueUrl": url, "MessageBody": "ok" }),
    );
    let msgs = m.receive(&url);
    assert_eq!(msgs.len(), 1);
    let receipt = msgs[0]["ReceiptHandle"].as_str().unwrap().to_string();

    let (status, out_of_range) = m.json(
        "sqs",
        "AmazonSQS.ChangeMessageVisibility",
        json!({ "QueueUrl": url, "ReceiptHandle": receipt, "VisibilityTimeout": 43201 }),
    );
    assert_eq!(status, 400, "{out_of_range}");

    m.ok(
        "sqs",
        "AmazonSQS.ChangeMessageVisibility",
        json!({ "QueueUrl": url, "ReceiptHandle": receipt, "VisibilityTimeout": 0 }),
    );
    let (status, not_inflight) = m.json(
        "sqs",
        "AmazonSQS.ChangeMessageVisibility",
        json!({ "QueueUrl": url, "ReceiptHandle": receipt, "VisibilityTimeout": 10 }),
    );
    assert_eq!(status, 400, "{not_inflight}");

    let fifo_url = m.ok(
        "sqs",
        "AmazonSQS.CreateQueue",
        json!({
            "QueueName": "orders.fifo",
            "Attributes": { "FifoQueue": "true", "ContentBasedDeduplication": "true" }
        }),
    )["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, fifo_delay) = m.json(
        "sqs",
        "AmazonSQS.SendMessage",
        json!({
            "QueueUrl": fifo_url,
            "MessageBody": "item",
            "MessageGroupId": "g1",
            "DelaySeconds": 5
        }),
    );
    assert_eq!(status, 400, "{fifo_delay}");

    let list = m.ok(
        "sqs",
        "AmazonSQS.ListQueues",
        json!({ "MaxResults": i64::from(u32::MAX) + 2 }),
    );
    assert_eq!(list["QueueUrls"].as_array().unwrap().len(), 2);
}
