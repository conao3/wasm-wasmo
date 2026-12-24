import json
import math
import time
from datetime import datetime, timedelta, timezone

import boto3
import pytest

import wasmo


def created_at(sqs, name):
    url = sqs.create_queue(QueueName=name)["QueueUrl"]
    attrs = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["CreatedTimestamp"])
    return int(attrs["Attributes"]["CreatedTimestamp"])


def test_advance_expires_visibility_timeouts(aws):
    sqs = boto3.client("sqs")
    url = sqs.create_queue(QueueName="q")["QueueUrl"]
    sqs.send_message(QueueUrl=url, MessageBody="m")

    def receive():
        return len(sqs.receive_message(QueueUrl=url).get("Messages", []))

    assert receive() == 1
    aws.advance(timedelta(seconds=29))
    assert receive() == 0
    aws.advance(2)
    assert receive() == 1


def test_set_time_moves_the_clock_and_reset_returns_it(aws):
    sqs = boto3.client("sqs")
    at = datetime(2030, 1, 1, tzinfo=timezone.utc)
    aws.set_time(at)
    assert created_at(sqs, "from-datetime") == pytest.approx(at.timestamp(), abs=60)
    aws.set_time(0)
    assert created_at(sqs, "from-number") == pytest.approx(0, abs=60)
    aws.reset()
    assert created_at(sqs, "present") == pytest.approx(time.time(), abs=60)


def test_clock_controls_reject_invalid_times_and_closed_mocks():
    mock = wasmo.Mock()
    with pytest.raises(ValueError, match="finite"):
        mock.advance(math.nan)
    with pytest.raises(ValueError, match="finite"):
        mock.set_time(math.inf)
    mock.close()
    with pytest.raises(RuntimeError, match="closed"):
        mock.advance(1)
    with pytest.raises(RuntimeError, match="closed"):
        mock.set_time(0)


def test_reset_keeps_handlers_and_deadlines_ignore_the_mock_clock(aws):
    aws.register_function("f", lambda event, context: context.get_remaining_time_in_millis())
    aws.reset()
    aws.set_time(0)
    lam = boto3.client("lambda")
    lam.create_function(
        FunctionName="f",
        Runtime="python3.12",
        Role="arn:aws:iam::000000000000:role/lambda",
        Handler="app.handler",
        Timeout=60,
        Code={"ZipFile": b"PK fake zip"},
    )
    remaining = json.load(lam.invoke(FunctionName="f")["Payload"])
    assert 0 < remaining <= 60_000


def test_twelve_digit_access_key_selects_the_account(aws):
    theirs = {"aws_access_key_id": "111122223333", "aws_secret_access_key": "test"}
    assert boto3.client("sts", **theirs).get_caller_identity()["Account"] == "111122223333"
    boto3.client("sqs", **theirs).create_queue(QueueName="theirs")
    assert boto3.client("sqs").list_queues().get("QueueUrls", []) == []
