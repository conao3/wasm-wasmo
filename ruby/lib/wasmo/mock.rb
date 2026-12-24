# frozen_string_literal: true

module Wasmo
  # An isolated in-process AWS.
  class Mock
    def initialize
      @lock = Mutex.new
      @clock = Clock.new
      @instance = Instance.new(@clock)
      @functions = {}
      @closed = false
      @generation = 0
    end

    # Binds the block to every invocation of the Lambda function named +name+.
    # It receives the decoded event and a FunctionContext and returns a
    # JSON-serializable response; an exception becomes a function error. It
    # runs outside the mock's lock, so it may call AWS through the same mock.
    def register_function(name, &handler)
      raise ArgumentError, "wasmo: register_function needs a name" if name.nil?
      raise ArgumentError, "wasmo: register_function needs a block" unless handler

      @lock.synchronize { @functions[name] = handler }
    end

    # Client options that send requests to this mock.
    def config
      {
        plugins: [Plugin.new(self)],
        region: REGION,
        endpoint: ENDPOINT,
        credentials: Aws::Credentials.new("test", "test")
      }
    end

    # Builds an AWS SDK client that talks to this mock.
    def client(klass, **options)
      base = config
      klass.new(**base, **options, plugins: base[:plugins] + Array(options[:plugins]))
    end

    # Drops all state and returns the clock to the wall clock. Existing clients
    # and registered functions keep working against the empty state.
    def reset
      old = @lock.synchronize do
        raise ClosedError, "wasmo: mock is closed" if @closed

        @generation += 1
        prev = @instance
        @clock = Clock.new
        @instance = Instance.new(@clock)
        prev
      end
      old.close(Error.new("wasmo: mock was reset during invocation"))
    end

    # Moves the mock's clock by +seconds+, so visibility timeouts, TTLs, and
    # everything else that depends on time pass without waiting. The clock
    # keeps ticking from there.
    def advance(seconds)
      move_clock { |clock| clock.advance(finite(seconds)) }
    end

    # Sets the mock's clock to +time+ (a Time or epoch seconds), from where it
    # keeps ticking.
    def set_time(time) # rubocop:disable Naming/AccessorMethodName
      move_clock { |clock| clock.set(finite(time)) }
    end

    def close
      inst = @lock.synchronize do
        @closed = true
        @generation += 1
        @instance
      end
      inst.close
    end

    Response = Struct.new(:status, :headers, :body)

    # Sends one raw HTTP request to the mock. Response headers are pairs in
    # wire order.
    def request(method, url, headers = [], body = "")
      meta = build_meta(method, url, headers)
      instance, gen, functions = snapshot
      res, data = instance.roundtrip(meta, body.b, functions) { check_alive!(instance, gen) }
      Response.new(res["status"], res["headers"], data)
    end

    private

    def finite(value)
      seconds = value.to_f
      raise ArgumentError, "wasmo: time must be finite" unless seconds.finite?

      seconds
    end

    def move_clock
      @lock.synchronize do
        raise ClosedError, "wasmo: mock is closed" if @closed

        yield @clock
      end
      nil
    end

    def snapshot
      @lock.synchronize do
        raise ClosedError, "wasmo: mock is closed" if @closed

        [@instance, @generation, @functions.dup]
      end
    end

    def check_alive!(instance, gen)
      @lock.synchronize do
        raise ClosedError, "wasmo: mock is closed" if @closed
        raise Error, "wasmo: mock was reset during invocation" if @generation != gen || !@instance.equal?(instance)
      end
    end

    def build_meta(method, url, headers)
      pairs = headers.map { |k, v| [k.to_s.downcase, v.to_s] }
      pairs << ["host", host(URI(url))] unless pairs.any? { |k, _| k == "host" }
      JSON.generate({ method: method, url: url, headers: pairs })
    end

    def host(uri)
      uri.port == uri.default_port ? uri.host : "#{uri.host}:#{uri.port}"
    end
  end
end
