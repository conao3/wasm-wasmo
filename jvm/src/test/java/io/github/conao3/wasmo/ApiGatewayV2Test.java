package io.github.conao3.wasmo;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.io.IOException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.core.SdkBytes;
import software.amazon.awssdk.http.HttpExecuteRequest;
import software.amazon.awssdk.http.HttpExecuteResponse;
import software.amazon.awssdk.http.SdkHttpFullRequest;
import software.amazon.awssdk.http.SdkHttpMethod;
import software.amazon.awssdk.services.apigatewayv2.ApiGatewayV2Client;
import software.amazon.awssdk.services.apigatewayv2.model.IntegrationType;
import software.amazon.awssdk.services.apigatewayv2.model.ProtocolType;
import software.amazon.awssdk.services.lambda.LambdaClient;
import software.amazon.awssdk.services.lambda.model.Runtime;

class ApiGatewayV2Test {
    private static HttpExecuteResponse get(Wasmo mock, String url) throws IOException {
        var request =
                SdkHttpFullRequest.builder().uri(URI.create(url)).method(SdkHttpMethod.GET).build();
        return mock.prepareRequest(HttpExecuteRequest.builder().request(request).build()).call();
    }

    private static String body(HttpExecuteResponse res) throws IOException {
        return new String(res.responseBody().orElseThrow().readAllBytes(), StandardCharsets.UTF_8);
    }

    @Test
    void httpApiRoutesPayloadV2AndQuickCreateToRegisteredHandlers() throws IOException {
        try (var mock = Wasmo.create()) {
            var lambda = Mocks.client(mock, LambdaClient.builder());
            var apigw = Mocks.client(mock, ApiGatewayV2Client.builder());
            var fn =
                    lambda.createFunction(
                                    r ->
                                            r.functionName("pets-v2")
                                                    .runtime(Runtime.JAVA21)
                                                    .role("arn:aws:iam::000000000000:role/lambda")
                                                    .handler("example.Handler")
                                                    .code(
                                                            c ->
                                                                    c.zipFile(
                                                                            SdkBytes.fromUtf8String(
                                                                                    "PK fake zip"))))
                            .functionArn();

            mock.registerFunction(
                    "pets-v2",
                    (event, context) -> {
                        var e = Json.parseObject(event);
                        var version = e.get("version");
                        var routeKey = e.get("routeKey");
                        var rawPath = e.get("rawPath");
                        var params = (Map<?, ?>) e.get("pathParameters");
                        var id = params == null ? "none" : params.get("id");
                        var vars = (Map<?, ?>) e.get("stageVariables");
                        var env = vars == null ? "default" : vars.get("env");
                        return "{\"statusCode\":200,\"headers\":{\"x-handled\":\"v2\"},\"body\":\"{\\\"version\\\":\\\""
                                + version
                                + "\\\",\\\"routeKey\\\":\\\""
                                + routeKey
                                + "\\\",\\\"rawPath\\\":\\\""
                                + rawPath
                                + "\\\",\\\"id\\\":\\\""
                                + id
                                + "\\\",\\\"env\\\":\\\""
                                + env
                                + "\\\"}\"}";
                    });

            var api = apigw.createApi(r -> r.name("shop-http").protocolType(ProtocolType.HTTP));
            var integration =
                    apigw.createIntegration(
                            r ->
                                    r.apiId(api.apiId())
                                            .integrationType(IntegrationType.AWS_PROXY)
                                            .integrationUri(fn)
                                            .payloadFormatVersion("2.0"));
            apigw.createRoute(
                    r ->
                            r.apiId(api.apiId())
                                    .routeKey("GET /pets/{id}")
                                    .target("integrations/" + integration.integrationId()));
            apigw.createStage(
                    r ->
                            r.apiId(api.apiId())
                                    .stageName("prod")
                                    .autoDeploy(true)
                                    .stageVariables(Map.of("env", "live")));

            var base = "https://" + api.apiId() + ".execute-api.us-east-1.amazonaws.com/prod";
            var res = get(mock, base + "/pets/42");
            assertEquals(200, res.httpResponse().statusCode());
            assertEquals("v2", res.httpResponse().firstMatchingHeader("x-handled").orElseThrow());
            var parsed = Json.parseObject(body(res));
            assertEquals("2.0", parsed.get("version"));
            assertEquals("GET /pets/{id}", parsed.get("routeKey"));
            assertEquals("/prod/pets/42", parsed.get("rawPath"));
            assertEquals("42", parsed.get("id"));
            assertEquals("live", parsed.get("env"));

            var missing = get(mock, base + "/unknown");
            assertEquals(404, missing.httpResponse().statusCode());
            assertEquals("{\"message\":\"Not Found\"}", body(missing));

            var quick =
                    apigw.createApi(
                            r -> r.name("quick-http").protocolType(ProtocolType.HTTP).target(fn));
            var quickRes = get(mock, quick.apiEndpoint() + "/any/path");
            assertEquals(200, quickRes.httpResponse().statusCode());
            var quickBody = Json.parseObject(body(quickRes));
            assertEquals("$default", quickBody.get("routeKey"));
            assertEquals("/any/path", quickBody.get("rawPath"));
        }
    }
}
