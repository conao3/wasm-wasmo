# frozen_string_literal: true

require "digest"
require "fileutils"
require "json"
require "securerandom"
require "uri"
require "wasmtime"

module Wasmo
  # The wall clock plus an offset, in epoch seconds.
  class Clock
    def initialize
      @offset = 0.0
    end

    def advance(seconds)
      @offset += seconds
    end

    def set(epoch)
      @offset = epoch - Process.clock_gettime(Process::CLOCK_REALTIME)
    end

    def now_ms
      (Process.clock_gettime(Process::CLOCK_REALTIME) + @offset) * 1000
    end
  end

  # The compiled module and host imports, shared by every mock in the process.
  # The machine code is cached under Gem.cache_home/wasmo, so only the first
  # process after an upgrade pays for compilation.
  module Runtime
    WASM_PATH = File.expand_path("wasmo.wasm", __dir__)
    LOAD_LOCK = Mutex.new

    class << self
      def instantiate
        engine, linker, mod = load
        store = Wasmtime::Store.new(engine)
        [store, linker.instantiate(store, mod)]
      end

      def compile(engine, cache_dir: default_cache_dir)
        bytes = File.binread(WASM_PATH)
        path = cache_path(engine, bytes, cache_dir)
        cached = load_cache(engine, path)
        return cached if cached

        mod = Wasmtime::Module.new(engine, bytes)
        store_cache(path, mod.serialize)
        mod
      end

      # Lets the host functions reach the calling request's queue and clock.
      def with_host(pending, clock)
        Thread.current[:wasmo_host] = [pending, clock]
        yield
      ensure
        Thread.current[:wasmo_host] = nil
      end

      private

      def load
        LOAD_LOCK.synchronize do
          @load ||= begin
            engine = Wasmtime::Engine.new
            [engine, linker(engine), compile(engine)]
          end
        end
      end

      def default_cache_dir
        File.join(Gem.cache_home, "wasmo")
      end

      def cache_path(engine, bytes, cache_dir)
        key = Digest::SHA256.hexdigest([bytes, engine.precompile_compatibility_key, Wasmtime::VERSION].join("\0"))
        File.join(cache_dir, "#{key}.cwasm")
      end

      def load_cache(engine, path)
        return nil unless File.exist?(path)

        Wasmtime::Module.deserialize_file(engine, path)
      rescue StandardError
        cleanup_tmp(path)
        nil
      end

      def store_cache(path, data)
        FileUtils.mkdir_p(File.dirname(path), mode: 0o700)
        tmp = "#{path}.#{Process.pid}.#{SecureRandom.hex(4)}"
        write_exclusive(tmp, data)
        File.rename(tmp, path)
      rescue SystemCallError
        cleanup_tmp(tmp)
      end

      def write_exclusive(tmp, data)
        File.open(tmp, File::WRONLY | File::CREAT | File::EXCL, 0o600) do |file|
          file.binmode
          file.write(data)
        end
      end

      def cleanup_tmp(tmp)
        return unless tmp

        FileUtils.rm_f(tmp)
      rescue SystemCallError
        nil
      end

      def linker(engine)
        linker = Wasmtime::Linker.new(engine)
        linker.func_new("wasmo", "now_ms", [], [:f64]) do |_caller|
          Thread.current[:wasmo_host].last.now_ms
        end
        linker.func_new("wasmo", "random_fill", %i[i32 i32], []) do |caller, ptr, len|
          caller.export("memory").to_memory.write(ptr & 0xffff_ffff, SecureRandom.bytes(len & 0xffff_ffff))
          nil
        end
        define_invoke(linker)
      end

      def define_invoke(linker)
        linker.func_new("wasmo", "invoke", %i[i32 i32 i32 i32],
                        []) do |caller, meta_ptr, meta_len, payload_ptr, payload_len|
          pending = Thread.current[:wasmo_host]&.first or raise Error, "wasmo: invoke outside a request"
          memory = caller.export("memory").to_memory
          pending << [memory.read(meta_ptr & 0xffff_ffff, meta_len),
                      memory.read(payload_ptr & 0xffff_ffff, payload_len)]
          nil
        end
        linker
      end
    end
  end

  # Drives one HTTP request and its Lambda callbacks against an Instance.
  class Roundtrip
    def initialize(instance, functions, &check_alive)
      @instance = instance
      @functions = functions
      @check_alive = check_alive
      @pending = []
      @active = nil
      @awaiting = ""
      @completed = false
    end

    def execute(meta, body)
      apply_answer(@instance.handle_call(meta, body, @pending))
      drain_pending
      finish_await
      @completed = true
      [@res, @body]
    ensure
      abort_remaining unless @completed
    end

    private

    def drain_pending
      until @pending.empty?
        @active, payload = @pending.shift
        res_obj, out_body, fatal = Function.run(@functions, @active, payload)
        @active = nil
        step_complete(res_obj, out_body, fatal)
      end
    end

    def step_complete(res_obj, out_body, fatal)
      res_obj[:await] = fatal ? "" : @awaiting
      answer = @instance.complete_call(JSON.generate(res_obj), out_body.b, @pending, &@check_alive)
      raise fatal if fatal

      apply_answer(answer) if answer
    end

    def finish_await
      return if @awaiting.empty?

      poll = JSON.generate({ await: @awaiting, cancelAwait: @awaiting })
      answer = @instance.complete_call(poll, "".b, @pending, &@check_alive)
      @completed = true
      apply_answer(answer) if answer
      raise Error, "wasmo: invocation #{@awaiting} was never answered" unless @awaiting.empty?
    end

    def apply_answer(frame)
      meta_len = frame.unpack1("N")
      @res = JSON.parse(frame.byteslice(4, meta_len))
      @body = frame.byteslice((4 + meta_len)..)
      @awaiting = @res["await"].to_s
    end

    def abort_remaining
      items = [@active, *@pending.map(&:first)].compact
      @pending.clear
      metas = items.filter_map { |raw| abort_meta(raw) }
      metas << JSON.generate({ await: "", cancelAwait: @awaiting }) unless @awaiting.empty?
      @instance.abort_calls(metas)
    end

    def abort_meta(raw_meta)
      id = JSON.parse(raw_meta)["id"]
      return nil if id.nil? || id.empty?

      JSON.generate({ id: id, await: "", error: { type: "AbortError", message: "invocation aborted" } })
    rescue StandardError
      nil
    end
  end

  # One WebAssembly instance. Calls are serialized because a wasm instance is
  # not reentrant.
  class Instance
    def initialize(clock)
      @clock = clock
      @lock = Mutex.new
      @poisoned = nil
      @close_error = nil
      @store, instance = Runtime.instantiate
      bind_exports(instance)
    end

    def roundtrip(meta, body, functions, &)
      Roundtrip.new(self, functions, &).execute(meta, body)
    end

    def handle_call(meta, body, pending)
      @lock.synchronize { call(@handle, meta, body, pending) }
    end

    def complete_call(meta, body, pending)
      @lock.synchronize do
        yield if block_given?
        call(@complete, meta, body, pending)
      end
    end

    def abort_calls(metas)
      @lock.synchronize do
        return if @store.nil? || @poisoned

        metas.each do |meta|
          call(@complete, meta, "".b, [])
        rescue StandardError
          nil
        end
      end
    end

    def closed?
      @lock.synchronize { @store.nil? }
    end

    def close(reason = nil)
      @lock.synchronize do
        @close_error ||= reason || ClosedError.new("wasmo: mock is closed")
        @store&.close
        @store = nil
      end
    end

    private

    def bind_exports(instance)
      @memory = instance.export("memory").to_memory
      @alloc = instance.export("wasmo_alloc").to_func
      @free = instance.export("wasmo_free").to_func
      @handle = instance.export("wasmo_handle").to_func
      @complete = instance.export("wasmo_complete").to_func
    end

    def call(func, meta, body, pending)
      raise(@close_error || ClosedError.new("wasmo: mock is closed")) if @store.nil?
      raise Error, "wasmo: instance poisoned by previous trap: #{@poisoned.message}" if @poisoned

      meta_ptr, body_ptr = put_pair(meta, body)
      invoke_func(func, [meta_ptr, meta.bytesize, body_ptr, body.bytesize], pending)
    end

    def invoke_func(func, args, pending)
      res = Runtime.with_host(pending, @clock) { func.call(*args) } & 0xffff_ffff_ffff_ffff
      res.zero? ? nil : read_frame(res)
    rescue StandardError => e
      @poisoned ||= e
      raise
    end

    def read_frame(res)
      ptr = res >> 32
      len = res & 0xffff_ffff
      frame = @memory.read(ptr, len)
      @free.call(ptr, len)
      frame
    end

    def put_pair(meta, body)
      meta_ptr = put(meta)
      [meta_ptr, put(body)]
    rescue StandardError => e
      free_quietly(meta_ptr, meta.bytesize) if meta_ptr
      @poisoned ||= e
      raise
    end

    def put(data)
      ptr = @alloc.call(data.bytesize) & 0xffff_ffff
      write_bytes(ptr, data) unless data.empty?
      ptr
    rescue StandardError => e
      @poisoned ||= e
      raise
    end

    def write_bytes(ptr, data)
      @memory.write(ptr, data)
    rescue StandardError
      free_quietly(ptr, data.bytesize)
      raise
    end

    def free_quietly(ptr, len)
      @free.call(ptr, len)
    rescue StandardError
      nil
    end
  end
end
