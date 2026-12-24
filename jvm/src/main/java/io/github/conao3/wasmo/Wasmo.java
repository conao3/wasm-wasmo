package io.github.conao3.wasmo;

import com.dylibso.chicory.runtime.ExportFunction;
import com.dylibso.chicory.runtime.HostFunction;
import com.dylibso.chicory.runtime.ImportValues;
import com.dylibso.chicory.runtime.Instance;
import com.dylibso.chicory.runtime.Memory;
import com.dylibso.chicory.wasm.types.FunctionType;
import com.dylibso.chicory.wasm.types.ValType;
import io.github.conao3.wasmo.internal.WasmoModule;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.time.Duration;
import java.time.Instant;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Deque;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.concurrent.ConcurrentHashMap;
import software.amazon.awssdk.auth.credentials.AwsBasicCredentials;
import software.amazon.awssdk.auth.credentials.AwsCredentialsProvider;
import software.amazon.awssdk.auth.credentials.StaticCredentialsProvider;
import software.amazon.awssdk.http.AbortableInputStream;
import software.amazon.awssdk.http.ExecutableHttpRequest;
import software.amazon.awssdk.http.HttpExecuteRequest;
import software.amazon.awssdk.http.HttpExecuteResponse;
import software.amazon.awssdk.http.SdkHttpClient;
import software.amazon.awssdk.http.SdkHttpResponse;
import software.amazon.awssdk.regions.Region;

/**
 * An isolated in-process AWS. Each instance owns its own WebAssembly instance, so state never leaks
 * between instances. Pass it to an SDK client builder with {@code httpClient}, together with {@link
 * #endpoint()}, {@link #region()} and {@link #credentialsProvider()}.
 */
public final class Wasmo implements SdkHttpClient {
    private static final URI ENDPOINT = URI.create("http://wasmo.local");
    private static final SecureRandom RANDOM = new SecureRandom();
    private static final AwsCredentialsProvider CREDENTIALS =
            StaticCredentialsProvider.create(AwsBasicCredentials.create("test", "test"));

    private Instance instance;
    private Memory memory;
    private ExportFunction alloc;
    private ExportFunction free;
    private ExportFunction handle;
    private ExportFunction complete;
    private final Map<String, FunctionHandler> functions = new ConcurrentHashMap<>();
    private Deque<byte[][]> current;
    private boolean closed;
    private long generation;
    private Throwable poisoned;

    /** What {@link #advance} and {@link #setTime} add to the wall clock. */
    private long clockOffsetMillis;

    /**
     * The answer to a raw {@link #request}.
     *
     * @param status the HTTP status code
     * @param headers the response headers by lower-case name
     * @param body the response body
     */
    public record Response(int status, Map<String, List<String>> headers, byte[] body) {
        /** The first value of the header with this name, in any case. */
        public Optional<String> header(String name) {
            return headers.getOrDefault(name.toLowerCase(Locale.ROOT), List.of()).stream()
                    .findFirst();
        }

        /** The body decoded as UTF-8. */
        public String bodyAsString() {
            return new String(body, StandardCharsets.UTF_8);
        }
    }

    private record DecodedFrame(Map<String, Object> res, byte[] frame, int bodyOffset) {}

    private record RunOutcome(byte[] meta, byte[] payload, Error fatal) {}

    private record InitialFrame(long generation, byte[] frame) {}

    private Wasmo() {
        instantiate();
    }

    private void instantiate() {
        instance =
                Instance.builder(WasmoModule.load())
                        .withImportValues(imports())
                        .withMachineFactory(WasmoModule::create)
                        .build();
        memory = instance.memory();
        alloc = instance.export("wasmo_alloc");
        free = instance.export("wasmo_free");
        handle = instance.export("wasmo_handle");
        complete = instance.export("wasmo_complete");
    }

    /** Starts a mock with empty state. */
    public static Wasmo create() {
        return new Wasmo();
    }

    private ImportValues imports() {
        var nowMs =
                new HostFunction(
                        "wasmo",
                        "now_ms",
                        FunctionType.of(List.of(), List.of(ValType.F64)),
                        (inst, args) ->
                                new long[] {
                                    Double.doubleToRawLongBits(
                                            System.currentTimeMillis() + clockOffsetMillis)
                                });
        var randomFill =
                new HostFunction(
                        "wasmo",
                        "random_fill",
                        FunctionType.of(List.of(ValType.I32, ValType.I32), List.of()),
                        (inst, args) -> {
                            var buf = new byte[(int) args[1]];
                            RANDOM.nextBytes(buf);
                            inst.memory().write((int) args[0], buf);
                            return null;
                        });
        var invoke =
                new HostFunction(
                        "wasmo",
                        "invoke",
                        FunctionType.of(
                                List.of(ValType.I32, ValType.I32, ValType.I32, ValType.I32),
                                List.of()),
                        (inst, args) -> {
                            if (current == null) {
                                throw new IllegalStateException("wasmo: invoke outside a request");
                            }
                            current.add(
                                    new byte[][] {
                                        inst.memory().readBytes((int) args[0], (int) args[1]),
                                        inst.memory().readBytes((int) args[2], (int) args[3])
                                    });
                            return null;
                        });
        return ImportValues.builder().addFunction(nowMs, randomFill, invoke).build();
    }

    /**
     * Binds a handler to every invocation of the Lambda function with this name, whatever code
     * CreateFunction was given. The handler runs outside the mock's lock, so it may call AWS
     * through the same mock.
     */
    public void registerFunction(String name, FunctionHandler handler) {
        Objects.requireNonNull(name, "name");
        Objects.requireNonNull(handler, "handler");
        functions.put(name, handler);
    }

    /**
     * Drops all state and returns the clock to the wall clock. Existing clients and registered
     * functions keep working against the empty state. A request that is still running a Lambda
     * handler fails.
     *
     * @throws IllegalStateException when the mock is closed
     */
    public synchronized void reset() {
        ensureNotClosed();
        instantiate();
        generation++;
        poisoned = null;
        clockOffsetMillis = 0;
    }

    /**
     * Moves the mock's clock by {@code duration}, so visibility timeouts, TTLs, and everything else
     * that depends on time pass without waiting. The clock keeps ticking from there.
     *
     * @throws IllegalStateException when the mock is closed
     */
    public synchronized void advance(Duration duration) {
        ensureNotClosed();
        clockOffsetMillis = Math.addExact(clockOffsetMillis, duration.toMillis());
    }

    /**
     * Sets the mock's clock to {@code time}, from where it keeps ticking.
     *
     * @throws IllegalStateException when the mock is closed
     */
    public synchronized void setTime(Instant time) {
        ensureNotClosed();
        clockOffsetMillis = Math.subtractExact(time.toEpochMilli(), System.currentTimeMillis());
    }

    /**
     * Sends a raw HTTP request without headers or body; see {@link #request(String, String, Map,
     * byte[])}.
     */
    public Response request(String method, String url) {
        return request(method, url, Map.of(), new byte[0]);
    }

    /**
     * Sends a raw HTTP request to the mock, such as an {@code execute-api} call or a presigned URL.
     * The URL reaches the mock as written, and the {@code host} header defaults to its authority.
     */
    public Response request(String method, String url, Map<String, String> headers, byte[] body) {
        var authority = URI.create(url).getRawAuthority();
        if (authority == null) {
            throw new IllegalArgumentException("wasmo: the url needs a host: " + url);
        }
        var pairs = new ArrayList<String[]>();
        headers.forEach(
                (name, value) -> pairs.add(new String[] {name.toLowerCase(Locale.ROOT), value}));
        var meta = encodeMeta(method, url, authority, pairs);
        var decoded = exchange(meta, body);
        var out = new LinkedHashMap<String, List<String>>();
        for (var pair : headerPairs(decoded)) {
            out.computeIfAbsent(pair[0].toLowerCase(Locale.ROOT), k -> new ArrayList<>())
                    .add(pair[1]);
        }
        return new Response(
                status(decoded),
                Collections.unmodifiableMap(out),
                Arrays.copyOfRange(decoded.frame(), decoded.bodyOffset(), decoded.frame().length));
    }

    public URI endpoint() {
        return ENDPOINT;
    }

    public Region region() {
        return Region.US_EAST_1;
    }

    public AwsCredentialsProvider credentialsProvider() {
        return CREDENTIALS;
    }

    @Override
    public String clientName() {
        return "wasmo";
    }

    @Override
    public synchronized void close() {
        closed = true;
        generation++;
        current = null;
        instance = null;
        memory = null;
        alloc = null;
        free = null;
        handle = null;
        complete = null;
    }

    @Override
    public ExecutableHttpRequest prepareRequest(HttpExecuteRequest request) {
        return new ExecutableHttpRequest() {
            @Override
            public HttpExecuteResponse call() throws IOException {
                return execute(request);
            }

            @Override
            public void abort() {}
        };
    }

    private static DecodedFrame decodeFrame(byte[] frame) {
        var buf = ByteBuffer.wrap(frame);
        int metaLen = buf.getInt();
        var res = Json.parseObject(new String(frame, 4, metaLen, StandardCharsets.UTF_8));
        return new DecodedFrame(res, frame, 4 + metaLen);
    }

    private synchronized InitialFrame startHandle(
            Deque<byte[][]> pending, byte[] meta, byte[] body) {
        ensureOpen(-1);
        long gen = generation;
        return new InitialFrame(gen, roundtripLocked(handle, pending, meta, body));
    }

    private synchronized byte[] completeStep(
            long expectedGen, Deque<byte[][]> pending, byte[] meta, byte[] body) {
        ensureOpen(expectedGen);
        return roundtripLocked(complete, pending, meta, body);
    }

    private synchronized void abortPending(
            long expectedGen, String awaiting, byte[][] active, Deque<byte[][]> pending) {
        if (closed || poisoned != null || generation != expectedGen) {
            return;
        }
        var ignored = new ArrayDeque<byte[][]>();
        if (active != null) {
            abortOne(active, ignored);
        }
        while (!pending.isEmpty()) {
            abortOne(pending.poll(), ignored);
        }
        if (awaiting != null && !awaiting.isEmpty()) {
            var sb = new StringBuilder("{\"await\":\"\",\"cancelAwait\":");
            Json.quote(sb, awaiting);
            sb.append('}');
            try {
                roundtripLocked(
                        complete,
                        ignored,
                        sb.toString().getBytes(StandardCharsets.UTF_8),
                        new byte[0]);
            } catch (Throwable ignoredErr) {
                // ignore secondary error during abort cleanup
            }
        }
    }

    private void abortOne(byte[][] inv, Deque<byte[][]> ignored) {
        try {
            var im = Json.parseObject(new String(inv[0], StandardCharsets.UTF_8));
            var id = (String) im.get("id");
            if (id == null || id.isEmpty()) {
                return;
            }
            var sb = new StringBuilder("{\"id\":");
            Json.quote(sb, id);
            sb.append(
                    ",\"await\":\"\",\"error\":{\"type\":\"Aborted\",\"message\":\"invocation aborted\"}}");
            roundtripLocked(
                    complete, ignored, sb.toString().getBytes(StandardCharsets.UTF_8), new byte[0]);
        } catch (Throwable ignoredErr) {
            // ignore secondary error during abort cleanup
        }
    }

    private HttpExecuteResponse execute(HttpExecuteRequest request) throws IOException {
        var http = request.httpRequest();
        byte[] body;
        if (request.contentStreamProvider().isPresent()) {
            try (InputStream in = request.contentStreamProvider().get().newStream()) {
                body = in.readAllBytes();
            }
        } else {
            body = new byte[0];
        }
        var headers = new ArrayList<String[]>();
        for (Map.Entry<String, List<String>> e : http.headers().entrySet()) {
            headers.add(
                    new String[] {
                        e.getKey().toLowerCase(Locale.ROOT), String.join(",", e.getValue())
                    });
        }
        var uri = http.getUri();
        var meta = encodeMeta(http.method().name(), uri.toString(), uri.getRawAuthority(), headers);
        var decoded = exchange(meta, body);
        var response = SdkHttpResponse.builder().statusCode(status(decoded));
        for (var pair : headerPairs(decoded)) {
            response.appendHeader(pair[0], pair[1]);
        }
        var frame = decoded.frame();
        int offset = decoded.bodyOffset();
        return HttpExecuteResponse.builder()
                .response(response.build())
                .responseBody(
                        AbortableInputStream.create(
                                new ByteArrayInputStream(frame, offset, frame.length - offset)))
                .build();
    }

    private static int status(DecodedFrame decoded) {
        return ((Number) decoded.res().get("status")).intValue();
    }

    private static List<String[]> headerPairs(DecodedFrame decoded) {
        var pairs = new ArrayList<String[]>();
        for (var kv : (List<?>) decoded.res().get("headers")) {
            var pair = (List<?>) kv;
            pairs.add(new String[] {(String) pair.get(0), (String) pair.get(1)});
        }
        return pairs;
    }

    /**
     * Runs one request and every Lambda invocation the module announces for it, until the response
     * no longer waits for one.
     */
    private DecodedFrame exchange(byte[] meta, byte[] body) {
        var pending = new ArrayDeque<byte[][]>();
        var initial = startHandle(pending, meta, body);
        long gen = initial.generation();
        var decoded = decodeFrame(initial.frame());
        var awaiting = (String) decoded.res().getOrDefault("await", "");
        if (awaiting == null) {
            awaiting = "";
        }
        boolean completed = false;
        byte[][] active = null;
        try {
            while (!pending.isEmpty()) {
                active = pending.poll();
                var outcome = run(active, awaiting);
                active = null;
                var answer = completeStep(gen, pending, outcome.meta(), outcome.payload());
                if (answer != null) {
                    decoded = decodeFrame(answer);
                    var nextAwait = (String) decoded.res().get("await");
                    awaiting = nextAwait == null ? "" : nextAwait;
                }
                if (outcome.fatal() != null) {
                    throw outcome.fatal();
                }
            }
            if (!awaiting.isEmpty()) {
                var poll = new StringBuilder("{\"await\":");
                Json.quote(poll, awaiting);
                poll.append(",\"cancelAwait\":");
                Json.quote(poll, awaiting);
                poll.append('}');
                var answer =
                        completeStep(
                                gen,
                                pending,
                                poll.toString().getBytes(StandardCharsets.UTF_8),
                                new byte[0]);
                completed = true;
                if (answer != null) {
                    decoded = decodeFrame(answer);
                    var nextAwait = (String) decoded.res().get("await");
                    awaiting = nextAwait == null ? "" : nextAwait;
                }
                if (!awaiting.isEmpty()) {
                    throw new IllegalStateException(
                            "wasmo: invocation " + awaiting + " was never answered");
                }
            }
            completed = true;
        } finally {
            if (!completed) {
                abortPending(gen, awaiting, active, pending);
            }
        }

        return decoded;
    }

    private static byte[] encodeMeta(
            String method, String url, String authority, List<String[]> headers) {
        if (headers.stream().noneMatch(h -> h[0].equals("host"))) {
            headers.add(0, new String[] {"host", authority});
        }
        var sb = new StringBuilder("{\"method\":");
        Json.quote(sb, method);
        sb.append(",\"url\":");
        Json.quote(sb, url);
        sb.append(",\"headers\":[");
        for (int i = 0; i < headers.size(); i++) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append('[');
            Json.quote(sb, headers.get(i)[0]);
            sb.append(',');
            Json.quote(sb, headers.get(i)[1]);
            sb.append(']');
        }
        return sb.append("]}").toString().getBytes(StandardCharsets.UTF_8);
    }

    private RunOutcome run(byte[][] invocation, String awaiting) {
        var meta = Json.parseObject(new String(invocation[0], StandardCharsets.UTF_8));
        var out = new StringBuilder("{\"id\":");
        Json.quote(out, (String) meta.get("id"));
        out.append(",\"await\":");
        Json.quote(out, awaiting);
        var handler = functions.get((String) meta.get("functionName"));
        if (handler == null) {
            return new RunOutcome(
                    out.append(",\"registered\":false}")
                            .toString()
                            .getBytes(StandardCharsets.UTF_8),
                    new byte[0],
                    null);
        }
        var context = new FunctionContext(meta);
        var payload = new byte[0];
        Error fatal = null;
        try {
            var result = handler.handle(new String(invocation[1], StandardCharsets.UTF_8), context);
            payload = (result == null ? "null" : result).getBytes(StandardCharsets.UTF_8);
        } catch (Throwable t) {
            out.append(",\"error\":{\"type\":");
            Json.quote(out, t.getClass().getName());
            out.append(",\"message\":");
            Json.quote(out, String.valueOf(t.getMessage()));
            out.append(",\"stackTrace\":[");
            var trace = t.getStackTrace();
            for (int i = 0; i < trace.length; i++) {
                if (i > 0) {
                    out.append(',');
                }
                Json.quote(out, trace[i].toString());
            }
            out.append("]}");
            if (t instanceof VirtualMachineError || t instanceof ThreadDeath) {
                fatal = (Error) t;
            }
        }
        out.append(",\"log\":");
        Json.quote(out, context.logText());
        return new RunOutcome(
                out.append('}').toString().getBytes(StandardCharsets.UTF_8), payload, fatal);
    }

    private void ensureNotClosed() {
        if (closed) {
            throw new IllegalStateException("wasmo: instance is closed");
        }
    }

    private void ensureOpen(long expectedGen) {
        ensureNotClosed();
        if (expectedGen >= 0 && generation != expectedGen) {
            throw new IllegalStateException("wasmo: instance was reset during invocation");
        }
        if (poisoned != null) {
            throw new IllegalStateException(
                    "wasmo: instance poisoned by previous trap: " + poisoned.getMessage(),
                    poisoned);
        }
    }

    private byte[] roundtripLocked(
            ExportFunction fn, Deque<byte[][]> pending, byte[] meta, byte[] body) {
        int metaPtr = put(meta);
        int bodyPtr;
        try {
            bodyPtr = put(body);
        } catch (Throwable t) {
            if (free != null) {
                try {
                    free.apply(metaPtr, meta.length);
                } catch (Throwable ignored) {
                    // ignore secondary trap during cleanup
                }
            }
            if (poisoned == null) {
                poisoned = t;
            }
            throw t;
        }
        current = pending;
        long res;
        try {
            res = fn.apply(metaPtr, meta.length, bodyPtr, body.length)[0];
        } catch (Throwable t) {
            poisoned = t;
            throw t;
        } finally {
            current = null;
        }
        if (res == 0) {
            return null;
        }
        int ptr = (int) (res >>> 32);
        int len = (int) res;
        try {
            var frame = memory.readBytes(ptr, len);
            free.apply(ptr, len);
            return frame;
        } catch (Throwable t) {
            poisoned = t;
            throw t;
        }
    }

    private int put(byte[] data) {
        int ptr;
        try {
            ptr = (int) alloc.apply(data.length)[0];
        } catch (Throwable t) {
            poisoned = t;
            throw t;
        }
        if (data.length > 0) {
            try {
                memory.write(ptr, data);
            } catch (Throwable t) {
                try {
                    free.apply(ptr, data.length);
                } catch (Throwable ignored) {
                    // ignore secondary trap during cleanup
                }
                poisoned = t;
                throw t;
            }
        }
        return ptr;
    }
}
