# frozen_string_literal: true

require_relative "test_helper"
require "aws-sdk-lambda"
require "aws-sdk-sqs"
require "aws-sdk-sts"

class ControlTest < Minitest::Test
  include WasmoTest

  def setup
    super
    @sqs = @aws.client(Aws::SQS::Client)
  end

  def created_at(name)
    url = @sqs.create_queue(queue_name: name).queue_url
    @sqs.get_queue_attributes(queue_url: url, attribute_names: ["CreatedTimestamp"])
        .attributes["CreatedTimestamp"].to_i
  end

  def test_advance_expires_visibility_timeouts
    url = @sqs.create_queue(queue_name: "q").queue_url
    @sqs.send_message(queue_url: url, message_body: "m")
    receive = -> { @sqs.receive_message(queue_url: url).messages.size }
    assert_equal 1, receive.call
    @aws.advance(29)
    assert_equal 0, receive.call
    @aws.advance(2)
    assert_equal 1, receive.call
  end

  def test_set_time_moves_the_clock_and_reset_returns_it
    at = Time.utc(2030, 1, 1)
    @aws.set_time(at)
    assert_in_delta at.to_i, created_at("from-time"), 60
    @aws.set_time(0)
    assert_in_delta 0, created_at("from-number"), 60
    @aws.reset
    assert_in_delta Time.now.to_i, created_at("present"), 60
  end

  def test_clock_controls_reject_invalid_times_and_closed_mocks
    aws = Wasmo::Mock.new
    assert_raises(ArgumentError) { aws.advance(Float::NAN) }
    assert_raises(ArgumentError) { aws.set_time(Float::INFINITY) }
    aws.close
    assert_raises(Wasmo::ClosedError) { aws.advance(1) }
    assert_raises(Wasmo::ClosedError) { aws.set_time(0) }
  end

  def test_reset_keeps_handlers_and_deadlines_ignore_the_mock_clock
    @aws.register_function("f") { |_event, context| context.get_remaining_time_in_millis }
    @aws.reset
    @aws.set_time(0)
    lambda = @aws.client(Aws::Lambda::Client)
    lambda.create_function(
      function_name: "f",
      runtime: "ruby3.3",
      role: "arn:aws:iam::000000000000:role/lambda",
      handler: "app.handler",
      timeout: 60,
      code: { zip_file: "PK fake zip" }
    )
    remaining = JSON.parse(lambda.invoke(function_name: "f").payload.string)
    assert_includes 1..60_000, remaining
  end

  def test_twelve_digit_access_key_selects_the_account
    credentials = Aws::Credentials.new("111122223333", "test")
    who = @aws.client(Aws::STS::Client, credentials: credentials).get_caller_identity
    assert_equal "111122223333", who.account
    @aws.client(Aws::SQS::Client, credentials: credentials).create_queue(queue_name: "theirs")
    assert_empty @sqs.list_queues.queue_urls
  end
end
