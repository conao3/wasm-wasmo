import base64
import json
import time
from concurrent.futures import ThreadPoolExecutor

import boto3
import pytest
from botocore.config import Config

import wasmo


def create_function(lam, name):
    lam.create_function(
        FunctionName=name,
        Runtime="python3.12",
        Role="arn:aws:iam::000000000000:role/lambda",
        Handler="app.handler",
        Code={"ZipFile": b"PK fake zip"},
        Environment={"Variables": {"GREETING": "hello"}},
    )


def test_invoke_runs_the_registered_handler(aws):
    lam = boto3.client("lambda")
    sqs = boto3.client("sqs")
    url = sqs.create_queue(QueueName="seen")["QueueUrl"]
    create_function(lam, "greet")

    def greet(event, context):
        context.log(f"event {event['n']}")
        sqs.send_message(QueueUrl=url, MessageBody=json.dumps(event))
        return {"message": f"{context.environment['GREETING']} from {context.function_name}"}

    aws.register_function("greet", greet)
    out = lam.invoke(FunctionName="greet", Payload=b'{"n": 1}', LogType="Tail")
    assert out["StatusCode"] == 200
    assert "FunctionError" not in out
    assert json.loads(out["Payload"].read()) == {"message": "hello from greet"}
    assert "event 1\nEND RequestId" in base64.b64decode(out["LogResult"]).decode()
    [msg] = sqs.receive_message(QueueUrl=url)["Messages"]
    assert json.loads(msg["Body"]) == {"n": 1}


def test_exceptions_are_function_errors(aws):
    lam = boto3.client("lambda")
    create_function(lam, "boom")

    def boom(event, context):
        raise ValueError("bad input")

    aws.register_function("boom", boom)
    out = lam.invoke(FunctionName="boom")
    assert out["FunctionError"] == "Unhandled"
    body = json.loads(out["Payload"].read())
    assert body["errorType"] == "ValueError"
    assert body["errorMessage"] == "bad input"

    create_function(lam, "unbound")
    out = lam.invoke(FunctionName="unbound")
    assert json.loads(out["Payload"].read())["errorType"] == "Runtime.HandlerNotFound"


def test_concurrent_callbacks_with_reentrant_calls_keep_responses_isolated(aws):
    lam = boto3.client("lambda")
    sts = boto3.client("sts")
    sqs = boto3.client("sqs")
    audit_url = sqs.create_queue(QueueName="audit")["QueueUrl"]
    create_function(lam, "correlate")

    def correlate(event, context):
        item_id = event["id"]
        time.sleep((5 - (item_id % 5)) * 0.002)
        account = sts.get_caller_identity()["Account"]
        if item_id % 3 == 0:
            sqs.send_message(QueueUrl=audit_url, MessageBody=json.dumps(event))
        return {"id": item_id, "account": account}

    aws.register_function("correlate", correlate)

    def invoke_one(expected_id):
        res = lam.invoke(
            FunctionName="correlate",
            Payload=json.dumps({"id": expected_id}).encode(),
        )
        assert res["StatusCode"] == 200
        assert "FunctionError" not in res
        return json.loads(res["Payload"].read())

    with ThreadPoolExecutor(8) as pool:
        results = list(pool.map(invoke_one, range(32)))

    for idx, got in enumerate(results):
        assert got == {"id": idx, "account": "000000000000"}


def test_handler_assertion_failure_does_not_wedge_invoke_or_sqs_esm(aws):
    lam = boto3.client("lambda")
    sqs = boto3.client("sqs")
    url = sqs.create_queue(QueueName="assert-jobs", Attributes={"VisibilityTimeout": "60"})[
        "QueueUrl"
    ]
    create_function(lam, "fragile")
    delivered = []

    def fragile(event, context):
        if "Records" in event:
            for record in event["Records"]:
                assert record["body"] != "assert-fail", "handler assertion failed on sqs message"
                delivered.append(record["body"])
            return {}
        assert event.get("mode") != "assert-fail", "handler assertion failed on direct invoke"
        return {"status": "recovered"}

    aws.register_function("fragile", fragile)

    bad = lam.invoke(FunctionName="fragile", Payload=b'{"mode":"assert-fail"}')
    assert bad["FunctionError"] == "Unhandled"

    good = lam.invoke(FunctionName="fragile", Payload=b'{"mode":"ok"}')
    assert "FunctionError" not in good
    assert json.loads(good["Payload"].read()) == {"status": "recovered"}

    lam.create_event_source_mapping(
        FunctionName="fragile",
        EventSourceArn="arn:aws:sqs:us-east-1:000000000000:assert-jobs",
        BatchSize=1,
    )
    sqs.send_message(QueueUrl=url, MessageBody="assert-fail")
    sqs.send_message(QueueUrl=url, MessageBody="after-assert")
    assert delivered == ["after-assert"]


def test_reset_and_close_during_handler_execution_fail_cleanly():
    mock = wasmo.Mock()
    try:
        no_retry = Config(retries={"max_attempts": 1})
        lam = mock.client("lambda", config=no_retry)
        sts = mock.client("sts", config=no_retry)
        create_function(lam, "resetter")

        def resetter(event, context):
            mock.reset()
            return {"done": True}

        mock.register_function("resetter", resetter)
        with pytest.raises(RuntimeError, match="reset during invocation"):
            lam.invoke(FunctionName="resetter")

        assert sts.get_caller_identity()["Account"] == "000000000000"

        create_function(lam, "closer")

        def closer(event, context):
            mock.close()
            return {"done": True}

        mock.register_function("closer", closer)
        with pytest.raises(RuntimeError, match="closed"):
            lam.invoke(FunctionName="closer")
    finally:
        mock.close()
