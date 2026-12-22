# frozen_string_literal: true

require_relative "test_helper"
require "aws-sdk-lambda"
require "aws-sdk-sqs"
require "aws-sdk-sts"
require "base64"

class LambdaTest < Minitest::Test
  include WasmoTest

  def setup
    super
    @lambda = @aws.client(Aws::Lambda::Client)
    @sqs = @aws.client(Aws::SQS::Client)
    @sts = @aws.client(Aws::STS::Client)
  end

  def create_function(name, client = @lambda)
    client.create_function(
      function_name: name,
      runtime: "ruby3.3",
      role: "arn:aws:iam::000000000000:role/lambda",
      handler: "app.handler",
      code: { zip_file: "PK fake zip" },
      environment: { variables: { "GREETING" => "hello" } }
    )
  end

  def test_invoke_runs_the_registered_handler
    url = @sqs.create_queue(queue_name: "seen").queue_url
    create_function("greet")
    @aws.register_function("greet") do |event, context|
      context.log("event #{event['n']}")
      @sqs.send_message(queue_url: url, message_body: JSON.generate(event))
      { "message" => "#{context.environment['GREETING']} from #{context.function_name}" }
    end

    out = @lambda.invoke(function_name: "greet", payload: '{"n":1}', log_type: "Tail")
    assert_equal 200, out.status_code
    assert_nil out.function_error
    assert_equal({ "message" => "hello from greet" }, JSON.parse(out.payload.read))
    assert_includes Base64.decode64(out.log_result), "event 1\nEND RequestId"
    assert_equal ['{"n":1}'], @sqs.receive_message(queue_url: url).messages.map(&:body)
  end

  def test_exceptions_are_function_errors
    create_function("boom")
    @aws.register_function("boom") { |_event, _context| raise ArgumentError, "bad input" }
    out = @lambda.invoke(function_name: "boom")
    assert_equal "Unhandled", out.function_error
    body = JSON.parse(out.payload.read)
    assert_equal "ArgumentError", body["errorType"]
    assert_equal "bad input", body["errorMessage"]

    create_function("unbound")
    out = @lambda.invoke(function_name: "unbound")
    assert_equal "Runtime.HandlerNotFound", JSON.parse(out.payload.read)["errorType"]
  end

  def test_concurrent_callbacks_with_reentrant_calls_keep_responses_isolated
    audit_url = @sqs.create_queue(queue_name: "audit").queue_url
    create_function("correlate")
    @aws.register_function("correlate") do |event, _context|
      id = event["id"]
      sleep((5 - (id % 5)) * 0.002)
      account = @sts.get_caller_identity.account
      @sqs.send_message(queue_url: audit_url, message_body: JSON.generate(event)) if (id % 3).zero?
      { "id" => id, "account" => account }
    end

    threads = Array.new(8) do |worker|
      Thread.new do
        4.times do |step|
          expected = (worker * 10) + step
          res = @lambda.invoke(function_name: "correlate", payload: JSON.generate({ "id" => expected }))
          raise "unexpected status #{res.status_code}" unless res.status_code == 200 && res.function_error.nil?

          got = JSON.parse(res.payload.read)
          want = { "id" => expected, "account" => "000000000000" }
          raise "cross-talk: expected #{want}, got #{got}" unless got == want
        end
      end
    end
    threads.each(&:value)
  end

  def test_handler_minitest_assertion_does_not_wedge_invoke_or_sqs_esm
    url = @sqs.create_queue(queue_name: "assert-jobs", attributes: { "VisibilityTimeout" => "60" }).queue_url
    create_function("fragile")
    lock = Mutex.new
    delivered = []
    @aws.register_function("fragile") do |event, _context|
      if event.key?("Records")
        event["Records"].each do |rec|
          flunk("handler assertion failed on sqs message") if rec["body"] == "assert-fail"
          lock.synchronize { delivered << rec["body"] }
        end
        {}
      else
        flunk("handler assertion failed on direct invoke") if event["mode"] == "assert-fail"
        { "status" => "recovered" }
      end
    end

    bad = @lambda.invoke(function_name: "fragile", payload: '{"mode":"assert-fail"}')
    assert_equal "Unhandled", bad.function_error

    good = @lambda.invoke(function_name: "fragile", payload: '{"mode":"ok"}')
    assert_nil good.function_error
    assert_equal({ "status" => "recovered" }, JSON.parse(good.payload.read))

    @lambda.create_event_source_mapping(
      function_name: "fragile",
      event_source_arn: "arn:aws:sqs:us-east-1:000000000000:assert-jobs",
      batch_size: 1
    )
    @sqs.send_message(queue_url: url, message_body: "assert-fail")
    @sqs.send_message(queue_url: url, message_body: "after-assert")
    assert_equal ["after-assert"], delivered
  end

  def test_reset_and_close_during_handler_execution_fail_cleanly
    lam = @aws.client(Aws::Lambda::Client, retry_limit: 0)
    sts = @aws.client(Aws::STS::Client, retry_limit: 0)
    create_function("resetter", lam)
    @aws.register_function("resetter") do |_event, _context|
      @aws.reset
      { "done" => true }
    end
    err = assert_raises(Wasmo::Error) { lam.invoke(function_name: "resetter") }
    assert_includes err.message, "reset during invocation"
    assert_equal "000000000000", sts.get_caller_identity.account

    create_function("closer", lam)
    @aws.register_function("closer") do |_event, _context|
      @aws.close
      { "done" => true }
    end
    assert_raises(Wasmo::ClosedError) { lam.invoke(function_name: "closer") }
  end
end
