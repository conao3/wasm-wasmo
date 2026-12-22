using System.Collections.Concurrent;
using System.Text;
using System.Text.Json;
using Amazon.Lambda;
using Amazon.Lambda.Model;
using Amazon.SecurityToken;
using Amazon.SecurityToken.Model;
using Amazon.SQS;
using Amazon.SQS.Model;

namespace Wasmo.Tests;

public class LambdaTest
{
    private static async Task CreateFunctionAsync(AmazonLambdaClient lambda, string name)
    {
        await lambda.CreateFunctionAsync(new CreateFunctionRequest
        {
            FunctionName = name,
            Runtime = Runtime.Dotnet8,
            Role = "arn:aws:iam::000000000000:role/lambda",
            Handler = "App::App.Function::Handler",
            Code = new FunctionCode { ZipFile = new MemoryStream(Encoding.UTF8.GetBytes("PK fake zip")) },
            Environment = new Amazon.Lambda.Model.Environment { Variables = new() { ["GREETING"] = "hello" } },
        });
    }

    [Fact]
    public async Task InvokeRunsTheRegisteredHandler()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        var queueUrl = (await sqs.CreateQueueAsync("seen")).QueueUrl;
        await CreateFunctionAsync(lambda, "greet");
        mock.RegisterFunction("greet", async (eventJson, context) =>
        {
            context.Log($"event {eventJson}");
            await sqs.SendMessageAsync(queueUrl, eventJson);
            return $"\"{context.Environment["GREETING"]} from {context.FunctionName}\"";
        });

        var response = await lambda.InvokeAsync(new InvokeRequest
        {
            FunctionName = "greet",
            Payload = "{\"n\":1}",
            LogType = LogType.Tail,
        });
        Assert.Equal(200, response.StatusCode);
        Assert.Null(response.FunctionError);
        Assert.Equal("\"hello from greet\"", Encoding.UTF8.GetString(response.Payload.ToArray()));
        var log = Encoding.UTF8.GetString(Convert.FromBase64String(response.LogResult));
        Assert.Contains("event {\"n\":1}\nEND RequestId", log, StringComparison.Ordinal);
        var received = await sqs.ReceiveMessageAsync(queueUrl);
        Assert.Equal("{\"n\":1}", Assert.Single(received.Messages).Body);
    }

    [Fact]
    public async Task ExceptionsAreFunctionErrors()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        await CreateFunctionAsync(lambda, "boom");
        mock.RegisterFunction("boom", string? (_, _) => throw new InvalidOperationException("bad input"));
        var response = await lambda.InvokeAsync(new InvokeRequest { FunctionName = "boom" });
        Assert.Equal("Unhandled", response.FunctionError);
        var body = Encoding.UTF8.GetString(response.Payload.ToArray());
        Assert.StartsWith("{\"errorMessage\":\"bad input\",\"errorType\":\"InvalidOperationException\"", body, StringComparison.Ordinal);
    }

    [Fact]
    public async Task ConcurrentCallbacksWithReentrantSdkCallsKeepResponsesIsolated()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        using var sts = new AmazonSecurityTokenServiceClient(mock.Configure(new AmazonSecurityTokenServiceConfig()));
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        var auditUrl = (await sqs.CreateQueueAsync("audit")).QueueUrl;
        await CreateFunctionAsync(lambda, "correlate");
        mock.RegisterFunction("correlate", async (eventJson, _) =>
        {
            using var doc = JsonDocument.Parse(eventJson);
            var id = doc.RootElement.GetProperty("id").GetInt32();
            await Task.Delay((5 - (id % 5)) * 2);
            var ident = await sts.GetCallerIdentityAsync(new GetCallerIdentityRequest());
            if (id % 3 == 0)
            {
                await sqs.SendMessageAsync(auditUrl, eventJson);
            }
            return JsonSerializer.Serialize(new { id, account = ident.Account });
        });

        var tasks = Enumerable.Range(0, 24).Select(async expectedId =>
        {
            var res = await lambda.InvokeAsync(new InvokeRequest
            {
                FunctionName = "correlate",
                Payload = JsonSerializer.Serialize(new { id = expectedId }),
            });
            Assert.Equal(200, res.StatusCode);
            Assert.Null(res.FunctionError);
            using var got = JsonDocument.Parse(res.Payload.ToArray());
            Assert.Equal(expectedId, got.RootElement.GetProperty("id").GetInt32());
            Assert.Equal("000000000000", got.RootElement.GetProperty("account").GetString());
        });
        await Task.WhenAll(tasks);
    }

    [Fact]
    public async Task HandlerAssertionFailureDoesNotWedgeSubsequentInvokesOrSqsEsm()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        var created = await sqs.CreateQueueAsync(new CreateQueueRequest
        {
            QueueName = "assert-jobs",
            Attributes = new Dictionary<string, string> { ["VisibilityTimeout"] = "60" },
        });
        await CreateFunctionAsync(lambda, "fragile");
        var delivered = new ConcurrentQueue<string>();
        mock.RegisterFunction("fragile", (eventJson, _) =>
        {
            using var doc = JsonDocument.Parse(eventJson);
            if (doc.RootElement.TryGetProperty("Records", out var records))
            {
                foreach (var record in records.EnumerateArray())
                {
                    var body = record.GetProperty("body").GetString()!;
                    if (body == "assert-fail")
                    {
                        Assert.Fail("handler assertion failed on sqs message");
                    }
                    delivered.Enqueue(body);
                }
                return "{}";
            }
            if (doc.RootElement.TryGetProperty("mode", out var mode) && mode.GetString() == "assert-fail")
            {
                Assert.Fail("handler assertion failed on direct invoke");
            }
            return "{\"status\":\"recovered\"}";
        });

        var bad = await lambda.InvokeAsync(new InvokeRequest
        {
            FunctionName = "fragile",
            Payload = "{\"mode\":\"assert-fail\"}",
        });
        Assert.Equal("Unhandled", bad.FunctionError);

        var good = await lambda.InvokeAsync(new InvokeRequest
        {
            FunctionName = "fragile",
            Payload = "{\"mode\":\"ok\"}",
        });
        Assert.Null(good.FunctionError);
        Assert.Equal("{\"status\":\"recovered\"}", Encoding.UTF8.GetString(good.Payload.ToArray()));

        await lambda.CreateEventSourceMappingAsync(new CreateEventSourceMappingRequest
        {
            FunctionName = "fragile",
            EventSourceArn = "arn:aws:sqs:us-east-1:000000000000:assert-jobs",
            BatchSize = 1,
        });
        await sqs.SendMessageAsync(created.QueueUrl, "assert-fail");
        await sqs.SendMessageAsync(created.QueueUrl, "after-assert");
        Assert.Equal(["after-assert"], delivered.ToArray());
    }

    [Fact]
    public async Task DisposeDuringHandlerExecutionFailsCleanly()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig { MaxErrorRetry = 0 }));
        await CreateFunctionAsync(lambda, "closer");
        mock.RegisterFunction("closer", (_, _) =>
        {
            mock.Dispose();
            return "\"done\"";
        });

        var error = await Record.ExceptionAsync(() => lambda.InvokeAsync(new InvokeRequest { FunctionName = "closer" }));
        while (error is not null and not ObjectDisposedException)
        {
            error = error.InnerException;
        }
        Assert.IsType<ObjectDisposedException>(error);
    }
}
