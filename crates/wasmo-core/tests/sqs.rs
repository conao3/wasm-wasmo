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

#[test]
fn list_queues_rejects_a_page_size_below_one() {
    let mut m = Mock::new();
    m.ok(
        "sqs",
        "AmazonSQS.CreateQueue",
        json!({ "QueueName": "paged" }),
    );
    for max in [0, -5] {
        let (status, body) = m.json("sqs", "AmazonSQS.ListQueues", json!({ "MaxResults": max }));
        assert_eq!(status, 400, "{body}");
        assert!(body.to_string().contains("InvalidParameterValue"), "{body}");
    }
}

#[test]
fn message_move_task_requires_an_existing_destination() {
    let mut m = Mock::new();
    let url = m.ok(
        "sqs",
        "AmazonSQS.CreateQueue",
        json!({ "QueueName": "source" }),
    )["QueueUrl"]
        .as_str()
        .unwrap()
        .to_string();
    m.ok(
        "sqs",
        "AmazonSQS.SendMessage",
        json!({ "QueueUrl": url, "MessageBody": "kept" }),
    );
    let source = "arn:aws:sqs:us-east-1:000000000000:source";
    let (status, body) = m.json(
        "sqs",
        "AmazonSQS.StartMessageMoveTask",
        json!({
            "SourceArn": source,
            "DestinationArn": "arn:aws:sqs:us-east-1:000000000000:missing"
        }),
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string().contains("ResourceNotFoundException"),
        "{body}"
    );
    let tasks = m.ok(
        "sqs",
        "AmazonSQS.ListMessageMoveTasks",
        json!({ "SourceArn": source }),
    );
    assert_eq!(tasks["Results"], json!([]));
    assert_eq!(m.receive(&url).len(), 1);
}
