package io.github.conao3.wasmo;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Base64;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.core.SdkBytes;
import software.amazon.awssdk.services.lambda.LambdaClient;
import software.amazon.awssdk.services.lambda.model.LogType;
import software.amazon.awssdk.services.lambda.model.Runtime;
import software.amazon.awssdk.services.sqs.SqsClient;
import software.amazon.awssdk.services.sqs.model.QueueAttributeName;
import software.amazon.awssdk.services.sts.StsClient;

class LambdaTest {
    private static void createFunction(LambdaClient lambda, String name) {
        lambda.createFunction(
                r ->
                        r.functionName(name)
                                .runtime(Runtime.JAVA21)
                                .role("arn:aws:iam::000000000000:role/lambda")
                                .handler("example.Handler")
                                .code(c -> c.zipFile(SdkBytes.fromUtf8String("PK fake zip")))
                                .environment(e -> e.variables(Map.of("GREETING", "hello"))));
    }

    @Test
    void invokeRunsTheRegisteredHandler() {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            var sqs = Mocks.client(mock, SqsClient.builder());
            var url = sqs.createQueue(r -> r.queueName("seen")).queueUrl();
            createFunction(lambda, "greet");
            mock.registerFunction(
                    "greet",
                    (event, context) -> {
                        context.log("event " + event);
                        sqs.sendMessage(r -> r.queueUrl(url).messageBody(event));
                        return "\""
                                + context.getEnvironment().get("GREETING")
                                + " from "
                                + context.getFunctionName()
                                + "\"";
                    });

            var out =
                    lambda.invoke(
                            r ->
                                    r.functionName("greet")
                                            .payload(SdkBytes.fromUtf8String("{\"n\":1}"))
                                            .logType(LogType.TAIL));
            assertEquals(200, out.statusCode());
            assertNull(out.functionError());
            assertEquals("\"hello from greet\"", out.payload().asUtf8String());
            var log =
                    new String(Base64.getDecoder().decode(out.logResult()), StandardCharsets.UTF_8);
            assertTrue(log.contains("event {\"n\":1}\nEND RequestId"), log);
            assertEquals(
                    "{\"n\":1}", sqs.receiveMessage(r -> r.queueUrl(url)).messages().get(0).body());
        }
    }

    @Test
    void exceptionsAreFunctionErrors() {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            createFunction(lambda, "boom");
            mock.registerFunction(
                    "boom",
                    (event, context) -> {
                        throw new IllegalArgumentException("bad input");
                    });
            var out = lambda.invoke(r -> r.functionName("boom"));
            assertEquals("Unhandled", out.functionError());
            var body = out.payload().asUtf8String();
            assertTrue(
                    body.startsWith(
                            "{\"errorMessage\":\"bad input\",\"errorType\":\"java.lang.IllegalArgumentException\",\"stackTrace\":["),
                    body);
        }
    }

    @Test
    void concurrentCallbacksWithReentrantSdkCallsDoNotCrossTalk() throws Exception {
        ExecutorService pool = Executors.newFixedThreadPool(8);
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            var sts = Mocks.client(mock, StsClient.builder());
            var sqs = Mocks.client(mock, SqsClient.builder());
            var auditUrl = sqs.createQueue(r -> r.queueName("audit")).queueUrl();
            createFunction(lambda, "correlate");
            mock.registerFunction(
                    "correlate",
                    (event, context) -> {
                        var parsed = Json.parseObject(event);
                        int id = ((Number) parsed.get("id")).intValue();
                        Thread.sleep((5 - (id % 5)) * 2L);
                        var account = sts.getCallerIdentity().account();
                        if (id % 3 == 0) {
                            sqs.sendMessage(r -> r.queueUrl(auditUrl).messageBody(event));
                        }
                        return "{\"id\":" + id + ",\"account\":\"" + account + "\"}";
                    });

            var futures = new ArrayList<Future<?>>();
            for (int i = 0; i < 32; i++) {
                int expectedId = i;
                futures.add(
                        pool.submit(
                                () -> {
                                    var res =
                                            lambda.invoke(
                                                    r ->
                                                            r.functionName("correlate")
                                                                    .payload(
                                                                            SdkBytes.fromUtf8String(
                                                                                    "{\"id\":"
                                                                                            + expectedId
                                                                                            + "}")));
                                    assertEquals(200, res.statusCode());
                                    assertNull(res.functionError());
                                    var got = Json.parseObject(res.payload().asUtf8String());
                                    assertEquals(expectedId, ((Number) got.get("id")).intValue());
                                    assertEquals("000000000000", got.get("account"));
                                }));
            }
            for (var f : futures) {
                f.get();
            }
        } finally {
            pool.shutdown();
        }
    }

    @Test
    void handlerAssertionFailureDoesNotWedgeSubsequentInvokesOrSqsEsm() {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            var sqs = Mocks.client(mock, SqsClient.builder());
            var url =
                    sqs.createQueue(
                                    r ->
                                            r.queueName("assert-jobs")
                                                    .attributes(
                                                            Map.of(
                                                                    QueueAttributeName
                                                                            .VISIBILITY_TIMEOUT,
                                                                    "60")))
                            .queueUrl();
            createFunction(lambda, "fragile");
            var delivered = new CopyOnWriteArrayList<String>();
            mock.registerFunction(
                    "fragile",
                    (event, context) -> {
                        var parsed = Json.parseObject(event);
                        var records = (List<?>) parsed.get("Records");
                        if (records != null) {
                            for (var item : records) {
                                var body = (String) ((Map<?, ?>) item).get("body");
                                if ("assert-fail".equals(body)) {
                                    fail("handler assertion failed on sqs message");
                                }
                                delivered.add(body);
                            }
                            return "{}";
                        }
                        if ("assert-fail".equals(parsed.get("mode"))) {
                            fail("handler assertion failed on direct invoke");
                        }
                        return "{\"status\":\"recovered\"}";
                    });

            var bad =
                    lambda.invoke(
                            r ->
                                    r.functionName("fragile")
                                            .payload(
                                                    SdkBytes.fromUtf8String(
                                                            "{\"mode\":\"assert-fail\"}")));
            assertEquals("Unhandled", bad.functionError());

            var good =
                    lambda.invoke(
                            r ->
                                    r.functionName("fragile")
                                            .payload(SdkBytes.fromUtf8String("{\"mode\":\"ok\"}")));
            assertNull(good.functionError());
            assertEquals("{\"status\":\"recovered\"}", good.payload().asUtf8String());

            lambda.createEventSourceMapping(
                    r ->
                            r.functionName("fragile")
                                    .eventSourceArn(
                                            "arn:aws:sqs:us-east-1:000000000000:assert-jobs")
                                    .batchSize(1));
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("assert-fail"));
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("after-assert"));
            assertEquals(List.of("after-assert"), delivered);
        }
    }

    @Test
    void closeDuringHandlerExecutionFailsCleanly() {
        var mock = Wasmo.create();
        try {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            createFunction(lambda, "closer");
            mock.registerFunction(
                    "closer",
                    (event, context) -> {
                        mock.close();
                        return "\"done\"";
                    });
            var err =
                    assertThrows(
                            Exception.class, () -> lambda.invoke(r -> r.functionName("closer")));
            boolean sawClosed = false;
            for (Throwable cur = err; cur != null; cur = cur.getCause()) {
                if (cur.getMessage() != null && cur.getMessage().contains("closed")) {
                    sawClosed = true;
                    break;
                }
            }
            assertTrue(sawClosed, "expected closed error in causal chain: " + err);
        } finally {
            mock.close();
        }
    }
}
