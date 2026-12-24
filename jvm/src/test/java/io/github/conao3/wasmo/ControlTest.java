package io.github.conao3.wasmo;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.time.Duration;
import java.time.Instant;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.auth.credentials.AwsBasicCredentials;
import software.amazon.awssdk.auth.credentials.StaticCredentialsProvider;
import software.amazon.awssdk.core.SdkBytes;
import software.amazon.awssdk.services.lambda.LambdaClient;
import software.amazon.awssdk.services.lambda.model.Runtime;
import software.amazon.awssdk.services.sqs.SqsClient;
import software.amazon.awssdk.services.sqs.model.QueueAttributeName;
import software.amazon.awssdk.services.sts.StsClient;

class ControlTest {
    /** Routes a raw request to S3; the mock reads the scope and ignores the signature. */
    private static final String AUTHORIZATION =
            "AWS4-HMAC-SHA256 Credential=test/20300101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=0";

    private static void createFunction(LambdaClient lambda, String name) {
        lambda.createFunction(
                r ->
                        r.functionName(name)
                                .runtime(Runtime.JAVA21)
                                .role("arn:aws:iam::000000000000:role/lambda")
                                .handler("example.Handler")
                                .timeout(60)
                                .code(c -> c.zipFile(SdkBytes.fromUtf8String("PK fake zip"))));
    }

    private static Instant createdAt(SqsClient sqs, String name) {
        var url = sqs.createQueue(r -> r.queueName(name)).queueUrl();
        var attrs =
                sqs.getQueueAttributes(
                        r -> r.queueUrl(url).attributeNames(QueueAttributeName.CREATED_TIMESTAMP));
        return Instant.ofEpochSecond(
                Long.parseLong(attrs.attributes().get(QueueAttributeName.CREATED_TIMESTAMP)));
    }

    private static void assertNear(Instant expected, Instant actual) {
        var distance = Duration.between(expected, actual).abs();
        assertTrue(distance.compareTo(Duration.ofMinutes(1)) < 0, "created at " + actual);
    }

    @Test
    void resetDropsStateAndKeepsClientsAndHandlers() {
        try (var mock = Wasmo.create()) {
            var sqs = Mocks.client(mock, SqsClient.builder());
            var lambda = Mocks.client(mock, LambdaClient.builder());
            mock.registerFunction("greeter", (event, context) -> "\"hi\"");
            for (int i = 0; i < 2; i++) {
                assertEquals(List.of(), sqs.listQueues().queueUrls());
                sqs.createQueue(r -> r.queueName("q"));
                createFunction(lambda, "greeter");
                var out = lambda.invoke(r -> r.functionName("greeter"));
                assertEquals("\"hi\"", out.payload().asUtf8String());
                mock.reset();
            }
        }
    }

    @Test
    void resetDuringHandlerExecutionFailsCleanly() {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            createFunction(lambda, "resetter");
            mock.registerFunction(
                    "resetter",
                    (event, context) -> {
                        mock.reset();
                        return "null";
                    });
            var error =
                    assertThrows(
                            Exception.class, () -> lambda.invoke(r -> r.functionName("resetter")));
            var messages = new StringBuilder();
            for (Throwable cur = error; cur != null; cur = cur.getCause()) {
                messages.append(cur.getMessage()).append('\n');
            }
            assertTrue(messages.toString().contains("reset during invocation"), messages::toString);
            createFunction(lambda, "resetter");
        }
    }

    @Test
    void advanceExpiresVisibilityTimeouts() {
        try (var mock = Wasmo.create()) {
            var sqs = Mocks.client(mock, SqsClient.builder());
            var url = sqs.createQueue(r -> r.queueName("q")).queueUrl();
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("m"));
            assertEquals(1, sqs.receiveMessage(r -> r.queueUrl(url)).messages().size());
            mock.advance(Duration.ofSeconds(29));
            assertEquals(0, sqs.receiveMessage(r -> r.queueUrl(url)).messages().size());
            mock.advance(Duration.ofSeconds(2));
            assertEquals(1, sqs.receiveMessage(r -> r.queueUrl(url)).messages().size());
        }
    }

    @Test
    void setTimeMovesTheClockAndResetReturnsIt() {
        try (var mock = Wasmo.create()) {
            var sqs = Mocks.client(mock, SqsClient.builder());
            var at = Instant.parse("2030-01-01T00:00:00Z");
            mock.setTime(at);
            assertNear(at, createdAt(sqs, "future"));
            mock.reset();
            assertNear(Instant.now(), createdAt(sqs, "present"));
        }
    }

    @Test
    void handlerDeadlinesIgnoreTheMockClock() {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            mock.setTime(Instant.EPOCH);
            createFunction(lambda, "f");
            mock.registerFunction("f", (event, context) -> "" + context.getRemainingTimeInMillis());
            var out = lambda.invoke(r -> r.functionName("f")).payload().asUtf8String();
            var remaining = Integer.parseInt(out);
            assertTrue(remaining > 0 && remaining <= 60_000, out);
        }
    }

    @Test
    void controlsFailAfterClose() {
        var mock = Wasmo.create();
        mock.close();
        assertThrows(IllegalStateException.class, mock::reset);
        assertThrows(IllegalStateException.class, () -> mock.advance(Duration.ZERO));
        assertThrows(IllegalStateException.class, () -> mock.setTime(Instant.EPOCH));
    }

    @Test
    void twelveDigitAccessKeySelectsTheAccount() {
        try (var mock = Wasmo.create()) {
            var theirs =
                    StaticCredentialsProvider.create(
                            AwsBasicCredentials.create("111122223333", "test"));
            var sts =
                    StsClient.builder()
                            .httpClient(mock)
                            .endpointOverride(mock.endpoint())
                            .region(mock.region())
                            .credentialsProvider(theirs)
                            .build();
            assertEquals("111122223333", sts.getCallerIdentity().account());
        }
    }

    @Test
    void requestSendsRawRequests() {
        try (var mock = Wasmo.create()) {
            var base = "https://raw.s3.us-east-1.amazonaws.com";
            var auth = Map.of("Authorization", AUTHORIZATION);
            assertEquals(200, mock.request("PUT", base + "/", auth, new byte[0]).status());
            byte[] body = {0, (byte) 0xff};
            var headers =
                    Map.of("Authorization", AUTHORIZATION, "Content-Type", "application/x-raw");
            assertEquals(200, mock.request("PUT", base + "/a/../b", headers, body).status());

            var got = mock.request("GET", base + "/a/../b", auth, new byte[0]);
            assertEquals(200, got.status());
            assertEquals("application/x-raw", got.header("Content-Type").orElseThrow());
            assertArrayEquals(body, got.body());

            var missing = mock.request("GET", base + "/b", auth, new byte[0]);
            assertEquals(404, missing.status());
            assertTrue(missing.bodyAsString().contains("NoSuchKey"), missing::bodyAsString);
            assertEquals(400, mock.request("GET", base + "/b").status());
            assertThrows(IllegalArgumentException.class, () -> mock.request("GET", "/b"));
        }
    }
}
