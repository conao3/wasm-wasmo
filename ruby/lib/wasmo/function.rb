# frozen_string_literal: true

module Wasmo
  # The invocation a registered handler runs, as the Lambda context object
  # describes it.
  class FunctionContext
    FIELDS = {
      function_name: "functionName",
      function_version: "functionVersion",
      invoked_function_arn: "invokedFunctionArn",
      memory_limit_in_mb: "memoryLimitInMB",
      aws_request_id: "awsRequestId",
      log_group_name: "logGroupName",
      log_stream_name: "logStreamName",
      invocation_type: "invocationType",
      client_context: "clientContext"
    }.freeze

    attr_reader(*FIELDS.keys, :environment)

    def initialize(meta)
      FIELDS.each { |attr, key| instance_variable_set(:"@#{attr}", meta[key]) }
      @environment = meta["environment"].freeze
      @deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + meta["timeoutSeconds"]
      @log = +""
      @log_lock = Mutex.new
    end

    def get_remaining_time_in_millis # rubocop:disable Naming/AccessorMethodName
      [((@deadline - Process.clock_gettime(Process::CLOCK_MONOTONIC)) * 1000).to_i, 0].max
    end

    # Appends a line to the invocation log that Invoke returns with LogType Tail.
    def log(message)
      @log_lock.synchronize do
        @log << message.to_s
        @log << "\n" unless @log.end_with?("\n")
      end
    end

    def log_text
      @log_lock.synchronize { @log.dup }
    end
  end

  # Runs the invocations the module announces through its invoke import.
  module Function
    FATAL_EXCEPTIONS = [SignalException, SystemExit, NoMemoryError].freeze

    def self.run(functions, meta_json, payload)
      meta = JSON.parse(meta_json)
      handler = functions[meta["functionName"]]
      return [{ id: meta["id"], registered: false }, "", nil] if handler.nil?

      context = FunctionContext.new(meta)
      result, body, fatal = answer(handler, payload, context)
      [{ id: meta["id"], **result, log: context.log_text }, body, fatal]
    end

    def self.answer(handler, payload, context)
      [{}, JSON.generate(handler.call(JSON.parse(payload), context)), nil]
    rescue Exception => e # rubocop:disable Lint/RescueException
      err = { type: e.class.name, message: e.message, stackTrace: e.backtrace || [] }
      fatal = FATAL_EXCEPTIONS.any? { |klass| e.is_a?(klass) } ? e : nil
      [{ error: err }, "", fatal]
    end
  end
end
