using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.Security.Cryptography;
using System.Text.Json;
using Amazon;
using Amazon.Runtime;
using Wasmtime;

namespace Wasmo;

/// <summary>
/// An isolated in-process AWS. Each mock owns its own WebAssembly instance, so state never leaks
/// between mocks. Pass a client config through <see cref="Configure{T}(T)"/> to point an AWS SDK
/// client at it.
/// </summary>
public sealed class WasmoMock : IDisposable
{
    /// <summary>The service URL every configured client sends to.</summary>
    public static readonly Uri Endpoint = new("http://wasmo.local");

    /// <summary>The region configured clients sign for.</summary>
    public static readonly RegionEndpoint Region = RegionEndpoint.USEast1;

    /// <summary>Dummy credentials accepted by the mock.</summary>
    public static readonly AWSCredentials Credentials = new BasicAWSCredentials("test", "test");

    private static readonly Lazy<Runtime> SharedRuntime = new(Runtime.Load);

    [ThreadStatic]
    private static HostCall? s_current;

    private readonly object _gate = new();
    private readonly ConcurrentDictionary<string, Func<string, FunctionContext, Task<string?>>> _functions = new();
    private readonly Handler _handler;
    private bool _disposed;
    private long _generation;
    private Exception? _poisoned;
    private Guest _guest;
    private TimeSpan _clockOffset;

    private WasmoMock()
    {
        _guest = new Guest(SharedRuntime.Value);
        _handler = new Handler(this);
    }

    /// <summary>Starts a mock with empty state.</summary>
    public static WasmoMock Create() => new();

    /// <summary>
    /// Points <paramref name="config"/> at this mock: service URL, signing region, dummy
    /// credentials, and an HTTP client factory that routes every request into the instance.
    /// </summary>
    public T Configure<T>(T config) where T : ClientConfig
    {
        config.ServiceURL = Endpoint.ToString();
        config.AuthenticationRegion = Region.SystemName;
        config.DefaultAWSCredentials = Credentials;
        config.HttpClientFactory = new ClientFactory(_handler);
        return config;
    }

    /// <summary>An <see cref="HttpMessageHandler"/> that answers every request from this mock.</summary>
    public HttpMessageHandler Handler => _handler;

    /// <summary>
    /// Binds a handler to every invocation of the Lambda function named <paramref name="name"/>,
    /// whatever code CreateFunction was given. The handler gets the event JSON and returns the
    /// response JSON; an exception becomes a function error. It runs outside the mock's lock, so it
    /// may call AWS through the same mock.
    /// </summary>
    public void RegisterFunction(string name, Func<string, FunctionContext, string?> handler)
    {
        ArgumentNullException.ThrowIfNull(name);
        ArgumentNullException.ThrowIfNull(handler);
        _functions[name] = (e, c) => Task.FromResult(handler(e, c));
    }

    /// <inheritdoc cref="RegisterFunction(string, Func{string, FunctionContext, string})"/>
    public void RegisterFunction(string name, Func<string, FunctionContext, Task<string?>> handler)
    {
        ArgumentNullException.ThrowIfNull(name);
        ArgumentNullException.ThrowIfNull(handler);
        _functions[name] = handler;
    }

    /// <summary>
    /// Drops all state and returns the clock to the wall clock. Existing clients and registered
    /// functions keep working against the empty state. A request that is still running a Lambda
    /// handler fails.
    /// </summary>
    /// <exception cref="ObjectDisposedException">The mock is disposed.</exception>
    public void Reset()
    {
        lock (_gate)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            var old = _guest;
            _guest = new Guest(SharedRuntime.Value);
            _generation++;
            _poisoned = null;
            _clockOffset = TimeSpan.Zero;
            old.Dispose();
        }
    }

    /// <summary>
    /// Moves the mock's clock by <paramref name="duration"/>, so visibility timeouts, TTLs, and
    /// everything else that depends on time pass without waiting. The clock keeps ticking from
    /// there.
    /// </summary>
    /// <exception cref="ObjectDisposedException">The mock is disposed.</exception>
    public void Advance(TimeSpan duration)
    {
        lock (_gate)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            _clockOffset += duration;
        }
    }

    /// <summary>Sets the mock's clock to <paramref name="time"/>, from where it keeps ticking.</summary>
    /// <exception cref="ObjectDisposedException">The mock is disposed.</exception>
    public void SetTime(DateTimeOffset time)
    {
        lock (_gate)
        {
            ObjectDisposedException.ThrowIf(_disposed, this);
            _clockOffset = time - DateTimeOffset.UtcNow;
        }
    }

    /// <summary>Releases the WebAssembly instance. Later requests throw.</summary>
    public void Dispose()
    {
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
            _generation++;
            _guest.Dispose();
        }
    }

    private static string AwaitToken(byte[] frame)
    {
        using var doc = JsonDocument.Parse(frame.AsMemory(4, MetaLength(frame)));
        return doc.RootElement.TryGetProperty("await", out var id) ? id.GetString() ?? "" : "";
    }

    internal async Task<byte[]> ExchangeAsync(byte[] meta, byte[] body, bool blocking)
    {
        var pending = new Queue<Invocation>();
        var (gen, frame) = StartHandle(pending, meta, body);
        var awaiting = AwaitToken(frame);
        var completed = false;
        Invocation? active = null;
        try
        {
            while (pending.TryDequeue(out var invocation))
            {
                active = invocation;
                var run = RunAsync(invocation, awaiting);
                var (resultMeta, payload) = blocking ? run.GetAwaiter().GetResult() : await run.ConfigureAwait(false);
                active = null;
                var answer = CompleteStep(gen, pending, resultMeta, payload);
                if (answer is not null)
                {
                    frame = answer;
                    awaiting = AwaitToken(frame);
                }
            }
            if (!string.IsNullOrEmpty(awaiting))
            {
                var pollMeta = EncodeCancelOrPoll(awaiting, awaiting);
                var answer = CompleteStep(gen, pending, pollMeta, []);
                completed = true;
                if (answer is not null)
                {
                    frame = answer;
                    awaiting = AwaitToken(frame);
                }
                if (!string.IsNullOrEmpty(awaiting))
                {
                    throw new InvalidOperationException($"wasmo: invocation {awaiting} was never answered");
                }
            }
            completed = true;
            return frame;
        }
        finally
        {
            if (!completed)
            {
                AbortPending(gen, awaiting, active, pending);
            }
        }
    }

    private static byte[] EncodeCancelOrPoll(string awaiting, string cancelAwait)
    {
        using var buffer = new MemoryStream();
        using var json = new Utf8JsonWriter(buffer);
        json.WriteStartObject();
        json.WriteString("await", awaiting);
        if (!string.IsNullOrEmpty(cancelAwait))
        {
            json.WriteString("cancelAwait", cancelAwait);
        }
        json.WriteEndObject();
        json.Flush();
        return buffer.ToArray();
    }

    private async Task<(byte[] Meta, byte[] Payload)> RunAsync(Invocation invocation, string awaiting)
    {
        using var doc = JsonDocument.Parse(invocation.Meta);
        var meta = doc.RootElement;
        var id = meta.GetProperty("id").GetString()!;
        using var buffer = new MemoryStream();
        using var json = new Utf8JsonWriter(buffer);
        json.WriteStartObject();
        json.WriteString("id", id);
        json.WriteString("await", awaiting);
        byte[] payload = [];
        if (!_functions.TryGetValue(meta.GetProperty("functionName").GetString()!, out var handler))
        {
            json.WriteBoolean("registered", false);
        }
        else
        {
            var context = new FunctionContext(meta);
            try
            {
                var result = await handler(System.Text.Encoding.UTF8.GetString(invocation.Payload), context).ConfigureAwait(false);
                payload = System.Text.Encoding.UTF8.GetBytes(result ?? "null");
            }
#pragma warning disable CA1031
            catch (Exception e)
#pragma warning restore CA1031
            {
                json.WriteStartObject("error");
                json.WriteString("type", e.GetType().Name);
                json.WriteString("message", e.Message);
                json.WriteStartArray("stackTrace");
                foreach (var line in (e.StackTrace ?? "").Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
                {
                    json.WriteStringValue(line);
                }
                json.WriteEndArray();
                json.WriteEndObject();
            }
            json.WriteString("log", context.LogText());
        }
        json.WriteEndObject();
        json.Flush();
        return (buffer.ToArray(), payload);
    }

    private (long Generation, byte[] Frame) StartHandle(Queue<Invocation> pending, ReadOnlySpan<byte> meta, ReadOnlySpan<byte> body)
    {
        lock (_gate)
        {
            EnsureOpen(-1);
            var gen = _generation;
            return (gen, CallLocked(_guest.Handle, pending, meta, body)!);
        }
    }

    private byte[]? CompleteStep(long expectedGen, Queue<Invocation> pending, ReadOnlySpan<byte> meta, ReadOnlySpan<byte> body)
    {
        lock (_gate)
        {
            EnsureOpen(expectedGen);
            return CallLocked(_guest.Complete, pending, meta, body);
        }
    }

    private void AbortPending(long expectedGen, string awaiting, Invocation? active, Queue<Invocation> pending)
    {
        lock (_gate)
        {
            if (_disposed || _poisoned is not null || _generation != expectedGen)
            {
                return;
            }
            var ignored = new Queue<Invocation>();
            if (active is not null)
            {
                AbortOne(active, ignored);
            }
            while (pending.TryDequeue(out var inv))
            {
                AbortOne(inv, ignored);
            }
            if (!string.IsNullOrEmpty(awaiting))
            {
                try
                {
                    CallLocked(_guest.Complete, ignored, EncodeCancelOrPoll("", awaiting), []);
                }
#pragma warning disable CA1031
                catch (Exception)
#pragma warning restore CA1031
                {
                }
            }
        }
    }

    private void AbortOne(Invocation inv, Queue<Invocation> ignored)
    {
        try
        {
            using var doc = JsonDocument.Parse(inv.Meta);
            if (!doc.RootElement.TryGetProperty("id", out var idProp))
            {
                return;
            }
            var id = idProp.GetString();
            if (string.IsNullOrEmpty(id))
            {
                return;
            }
            using var buffer = new MemoryStream();
            using var json = new Utf8JsonWriter(buffer);
            json.WriteStartObject();
            json.WriteString("id", id);
            json.WriteString("await", "");
            json.WriteStartObject("error");
            json.WriteString("type", "Aborted");
            json.WriteString("message", "invocation aborted");
            json.WriteEndObject();
            json.WriteEndObject();
            json.Flush();
            CallLocked(_guest.Complete, ignored, buffer.ToArray(), []);
        }
#pragma warning disable CA1031
        catch (Exception)
#pragma warning restore CA1031
        {
        }
    }

    private void EnsureOpen(long expectedGen)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        if (expectedGen >= 0 && _generation != expectedGen)
        {
            throw new InvalidOperationException("wasmo: mock was reset during invocation");
        }
        if (_poisoned is not null)
        {
            throw new InvalidOperationException($"wasmo: instance poisoned by previous trap: {_poisoned.Message}", _poisoned);
        }
    }

    private byte[]? CallLocked(Func<int, int, int, int, long> fn, Queue<Invocation> pending, ReadOnlySpan<byte> meta, ReadOnlySpan<byte> body)
    {
        var metaPtr = Put(meta);
        int bodyPtr;
        try
        {
            bodyPtr = Put(body);
        }
        catch (Exception ex)
        {
            try
            {
                _guest.Free(metaPtr, meta.Length);
            }
#pragma warning disable CA1031
            catch (Exception)
#pragma warning restore CA1031
            {
            }
            _poisoned ??= ex;
            throw;
        }
        s_current = new HostCall(pending, _clockOffset);
        ulong res;
        try
        {
            res = (ulong)fn(metaPtr, meta.Length, bodyPtr, body.Length);
        }
        catch (Exception ex)
        {
            _poisoned ??= ex;
            throw;
        }
        finally
        {
            s_current = null;
        }
        if (res == 0)
        {
            return null;
        }
        var ptr = (int)(res >> 32);
        var len = (int)(uint)res;
        try
        {
            var frame = _guest.Memory.GetSpan((uint)ptr, len).ToArray();
            _guest.Free(ptr, len);
            return frame;
        }
        catch (Exception ex)
        {
            _poisoned ??= ex;
            throw;
        }
    }

    private int Put(ReadOnlySpan<byte> data)
    {
        int ptr;
        try
        {
            ptr = _guest.Alloc(data.Length);
        }
        catch (Exception ex)
        {
            _poisoned ??= ex;
            throw;
        }
        if (data.Length > 0)
        {
            try
            {
                data.CopyTo(_guest.Memory.GetSpan((uint)ptr, data.Length));
            }
            catch (Exception ex)
            {
                try
                {
                    _guest.Free(ptr, data.Length);
                }
#pragma warning disable CA1031
                catch (Exception)
#pragma warning restore CA1031
                {
                }
                _poisoned ??= ex;
                throw;
            }
        }
        return ptr;
    }

    internal static int MetaLength(byte[] frame) => (int)BinaryPrimitives.ReadUInt32BigEndian(frame);

    private static InvalidOperationException Missing(string name) => new($"wasmo: module does not export {name}");

    private sealed class Runtime
    {
        public required Engine Engine { get; init; }
        public required Module Module { get; init; }
        public required Linker Linker { get; init; }

        public static Runtime Load()
        {
            using var stream = typeof(WasmoMock).Assembly.GetManifestResourceStream("wasmo.wasm")
                ?? throw new InvalidOperationException("wasmo: embedded wasmo.wasm is missing");
            using var bytes = new MemoryStream();
            stream.CopyTo(bytes);
            var engine = new Engine();
            var module = Module.FromBytes(engine, "wasmo", bytes.ToArray());
            var linker = new Linker(engine);
            linker.DefineFunction("wasmo", "now_ms", () =>
                (DateTime.UtcNow - DateTime.UnixEpoch + (s_current?.ClockOffset ?? TimeSpan.Zero)).TotalMilliseconds);
            linker.DefineFunction("wasmo", "random_fill", (Caller caller, int ptr, int len) =>
            {
                var memory = caller.GetMemory("memory") ?? throw Missing("memory");
                RandomNumberGenerator.Fill(memory.GetSpan((uint)ptr, len));
            });
            linker.DefineFunction("wasmo", "invoke", (Caller caller, int metaPtr, int metaLen, int payloadPtr, int payloadLen) =>
            {
                var memory = caller.GetMemory("memory") ?? throw Missing("memory");
                var call = s_current ?? throw new InvalidOperationException("wasmo: invoke outside a request");
                call.Pending.Enqueue(new Invocation(
                    memory.GetSpan((uint)metaPtr, metaLen).ToArray(),
                    memory.GetSpan((uint)payloadPtr, payloadLen).ToArray()));
            });
            return new Runtime { Engine = engine, Module = module, Linker = linker };
        }
    }

    /// <summary>One WebAssembly instance and its exports.</summary>
    private sealed class Guest : IDisposable
    {
        private readonly Store _store;

        public Guest(Runtime runtime)
        {
            _store = new Store(runtime.Engine);
            var instance = runtime.Linker.Instantiate(_store, runtime.Module);
            Memory = instance.GetMemory("memory") ?? throw Missing("memory");
            Alloc = instance.GetFunction<int, int>("wasmo_alloc") ?? throw Missing("wasmo_alloc");
            Free = instance.GetAction<int, int>("wasmo_free") ?? throw Missing("wasmo_free");
            Handle = instance.GetFunction<int, int, int, int, long>("wasmo_handle") ?? throw Missing("wasmo_handle");
            Complete = instance.GetFunction<int, int, int, int, long>("wasmo_complete") ?? throw Missing("wasmo_complete");
        }

        public Memory Memory { get; }

        public Func<int, int> Alloc { get; }

        public Action<int, int> Free { get; }

        public Func<int, int, int, int, long> Handle { get; }

        public Func<int, int, int, int, long> Complete { get; }

        public void Dispose() => _store.Dispose();
    }

    /// <summary>What the host imports need to know about the module call that reaches them.</summary>
    private sealed record HostCall(Queue<Invocation> Pending, TimeSpan ClockOffset);

    private sealed record Invocation(byte[] Meta, byte[] Payload);

    private sealed class ClientFactory(Handler handler) : HttpClientFactory
    {
        public override HttpClient CreateHttpClient(IClientConfig clientConfig) =>
            new(handler, disposeHandler: false) { Timeout = Timeout.InfiniteTimeSpan };

        public override bool UseSDKHttpClientCaching(IClientConfig clientConfig) => false;

        public override bool DisposeHttpClientsAfterUse(IClientConfig clientConfig) => false;

        public override string GetConfigUniqueString(IClientConfig clientConfig) => "wasmo";
    }
}
