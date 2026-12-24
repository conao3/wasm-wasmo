using System.Globalization;
using System.Text;
using Amazon.Lambda;
using Amazon.Lambda.Model;
using Amazon.Runtime;
using Amazon.SecurityToken;
using Amazon.SecurityToken.Model;
using Amazon.SQS;
using Amazon.SQS.Model;

namespace Wasmo.Tests;

public class ControlTest
{
    private static Task<CreateFunctionResponse> CreateFunctionAsync(AmazonLambdaClient lambda, string name) =>
        lambda.CreateFunctionAsync(new CreateFunctionRequest
        {
            FunctionName = name,
            Runtime = Runtime.Dotnet8,
            Role = "arn:aws:iam::000000000000:role/lambda",
            Handler = "App::App.Function::Handler",
            Timeout = 60,
            Code = new FunctionCode { ZipFile = new MemoryStream(Encoding.UTF8.GetBytes("PK fake zip")) },
        });

    private static async Task<DateTimeOffset> CreatedAtAsync(AmazonSQSClient sqs, string name)
    {
        var url = (await sqs.CreateQueueAsync(name)).QueueUrl;
        var attrs = await sqs.GetQueueAttributesAsync(url, ["CreatedTimestamp"]);
        return DateTimeOffset.FromUnixTimeSeconds(long.Parse(attrs.Attributes["CreatedTimestamp"], CultureInfo.InvariantCulture));
    }

    private static async Task<int> ReceiveAsync(AmazonSQSClient sqs, string url) =>
        (await sqs.ReceiveMessageAsync(new ReceiveMessageRequest { QueueUrl = url })).Messages?.Count ?? 0;

    [Fact]
    public async Task ResetDropsStateAndKeepsClientsAndHandlers()
    {
        using var mock = WasmoMock.Create();
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        mock.RegisterFunction("greeter", (_, _) => "\"hi\"");
        for (var i = 0; i < 2; i++)
        {
            Assert.Empty((await sqs.ListQueuesAsync("")).QueueUrls ?? []);
            await sqs.CreateQueueAsync("q");
            await CreateFunctionAsync(lambda, "greeter");
            var res = await lambda.InvokeAsync(new InvokeRequest { FunctionName = "greeter" });
            Assert.Equal("\"hi\"", Encoding.UTF8.GetString(res.Payload.ToArray()));
            mock.Reset();
        }
    }

    [Fact]
    public async Task ResetDuringHandlerExecutionFailsCleanly()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig { MaxErrorRetry = 0 }));
        await CreateFunctionAsync(lambda, "resetter");
        mock.RegisterFunction("resetter", (_, _) =>
        {
            mock.Reset();
            return "null";
        });

        var error = await Record.ExceptionAsync(() => lambda.InvokeAsync(new InvokeRequest { FunctionName = "resetter" }));

        Assert.Contains("reset during invocation", error?.ToString());
        await CreateFunctionAsync(lambda, "resetter");
    }

    [Fact]
    public async Task AdvanceExpiresVisibilityTimeouts()
    {
        using var mock = WasmoMock.Create();
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        var url = (await sqs.CreateQueueAsync("q")).QueueUrl;
        await sqs.SendMessageAsync(url, "m");
        Assert.Equal(1, await ReceiveAsync(sqs, url));
        mock.Advance(TimeSpan.FromSeconds(29));
        Assert.Equal(0, await ReceiveAsync(sqs, url));
        mock.Advance(TimeSpan.FromSeconds(2));
        Assert.Equal(1, await ReceiveAsync(sqs, url));
    }

    [Fact]
    public async Task SetTimeMovesTheClockAndResetReturnsIt()
    {
        using var mock = WasmoMock.Create();
        using var sqs = new AmazonSQSClient(mock.Configure(new AmazonSQSConfig()));
        var at = new DateTimeOffset(2030, 1, 1, 0, 0, 0, TimeSpan.Zero);
        mock.SetTime(at);
        Assert.Equal(at, await CreatedAtAsync(sqs, "future"), TimeSpan.FromMinutes(1));
        mock.Reset();
        Assert.Equal(DateTimeOffset.UtcNow, await CreatedAtAsync(sqs, "present"), TimeSpan.FromMinutes(1));
    }

    [Fact]
    public async Task HandlerDeadlinesIgnoreTheMockClock()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        mock.SetTime(DateTimeOffset.UnixEpoch);
        await CreateFunctionAsync(lambda, "f");
        var remaining = TimeSpan.Zero;
        mock.RegisterFunction("f", (_, context) =>
        {
            remaining = context.RemainingTime;
            return "null";
        });
        await lambda.InvokeAsync(new InvokeRequest { FunctionName = "f" });
        Assert.InRange(remaining, TimeSpan.FromTicks(1), TimeSpan.FromSeconds(60));
    }

    [Fact]
    public void ControlsFailAfterDispose()
    {
        var mock = WasmoMock.Create();
        mock.Dispose();
        Assert.Throws<ObjectDisposedException>(mock.Reset);
        Assert.Throws<ObjectDisposedException>(() => mock.Advance(TimeSpan.Zero));
        Assert.Throws<ObjectDisposedException>(() => mock.SetTime(DateTimeOffset.UnixEpoch));
    }

    [Fact]
    public async Task TwelveDigitAccessKeySelectsTheAccount()
    {
        using var mock = WasmoMock.Create();
        var theirs = new BasicAWSCredentials("111122223333", "test");
        using var sts = new AmazonSecurityTokenServiceClient(theirs, mock.Configure(new AmazonSecurityTokenServiceConfig()));
        var who = await sts.GetCallerIdentityAsync(new GetCallerIdentityRequest());
        Assert.Equal("111122223333", who.Account);
    }
}
