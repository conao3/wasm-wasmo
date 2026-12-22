import assert from "node:assert/strict";
import { test } from "node:test";
import {
  ApiGatewayV2Client,
  CreateApiCommand,
  CreateIntegrationCommand,
  CreateRouteCommand,
  CreateStageCommand,
} from "@aws-sdk/client-apigatewayv2";
import { CreateFunctionCommand, LambdaClient } from "@aws-sdk/client-lambda";
import type { HttpRequest } from "@smithy/types";
import { mockAws, type WasmoMock } from "../dist/index.js";

async function send(
  aws: WasmoMock,
  method: string,
  hostname: string,
  path: string,
  query: Record<string, string> = {},
): Promise<{ status: number; headers: Record<string, string>; body: string }> {
  const request: HttpRequest = {
    protocol: "https:",
    hostname,
    path,
    method,
    query,
    headers: { host: hostname },
  };
  const { response } = await aws.clientConfig.requestHandler.handle(request);
  const chunks: Buffer[] = [];
  for await (const chunk of response.body as AsyncIterable<Buffer>) chunks.push(Buffer.from(chunk));
  return {
    status: response.statusCode,
    headers: response.headers,
    body: Buffer.concat(chunks).toString(),
  };
}

test("an http api routes payload format 2.0 and quick-create default routes to handlers", async () => {
  const aws = mockAws();
  const lambda = new LambdaClient(aws.clientConfig);
  const gw = new ApiGatewayV2Client(aws.clientConfig);

  const { FunctionArn } = await lambda.send(
    new CreateFunctionCommand({
      FunctionName: "pets-v2",
      Runtime: "nodejs20.x",
      Role: "arn:aws:iam::000000000000:role/lambda",
      Handler: "index.handler",
      Code: { ZipFile: new TextEncoder().encode("PK fake zip") },
    }),
  );
  aws.registerFunction(
    "pets-v2",
    async (event: {
      version: string;
      routeKey: string;
      rawPath: string;
      pathParameters?: Record<string, string>;
      queryStringParameters?: Record<string, string>;
      stageVariables?: Record<string, string>;
    }) => ({
      statusCode: 200,
      headers: { "x-handled-by": "pets-v2" },
      body: JSON.stringify({
        version: event.version,
        routeKey: event.routeKey,
        rawPath: event.rawPath,
        id: event.pathParameters?.id,
        q: event.queryStringParameters?.q,
        env: event.stageVariables?.env,
      }),
    }),
  );

  const api = await gw.send(new CreateApiCommand({ Name: "shop-http", ProtocolType: "HTTP" }));
  const integration = await gw.send(
    new CreateIntegrationCommand({
      ApiId: api.ApiId,
      IntegrationType: "AWS_PROXY",
      IntegrationUri: FunctionArn,
      PayloadFormatVersion: "2.0",
    }),
  );
  await gw.send(
    new CreateRouteCommand({
      ApiId: api.ApiId,
      RouteKey: "GET /pets/{id}",
      Target: `integrations/${integration.IntegrationId}`,
    }),
  );
  await gw.send(
    new CreateStageCommand({
      ApiId: api.ApiId,
      StageName: "prod",
      AutoDeploy: true,
      StageVariables: { env: "live" },
    }),
  );

  const host = `${api.ApiId}.execute-api.us-east-1.amazonaws.com`;
  const res = await send(aws, "GET", host, "/prod/pets/42", { q: "cat" });
  assert.equal(res.status, 200);
  assert.equal(res.headers["x-handled-by"], "pets-v2");
  assert.deepEqual(JSON.parse(res.body), {
    version: "2.0",
    routeKey: "GET /pets/{id}",
    rawPath: "/prod/pets/42",
    id: "42",
    q: "cat",
    env: "live",
  });

  const missing = await send(aws, "GET", host, "/prod/unknown");
  assert.equal(missing.status, 404);
  assert.deepEqual(JSON.parse(missing.body), { message: "Not Found" });

  const quick = await gw.send(
    new CreateApiCommand({
      Name: "quick-http",
      ProtocolType: "HTTP",
      Target: FunctionArn,
    }),
  );
  const quickHost = new URL(quick.ApiEndpoint!).hostname;
  const quickRes = await send(aws, "GET", quickHost, "/any/subpath", { q: "fast" });
  assert.equal(quickRes.status, 200);
  assert.deepEqual(JSON.parse(quickRes.body), {
    version: "2.0",
    routeKey: "$default",
    rawPath: "/any/subpath",
    q: "fast",
  });

  aws.close();
});
