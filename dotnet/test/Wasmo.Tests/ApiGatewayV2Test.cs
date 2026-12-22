using System.Net;
using System.Text;
using System.Text.Json;
using Amazon.ApiGatewayV2;
using Amazon.ApiGatewayV2.Model;
using Amazon.Lambda;
using Amazon.Lambda.Model;

namespace Wasmo.Tests;

public class ApiGatewayV2Test
{
    [Fact]
    public async Task HttpApiRoutesPayloadV2AndQuickCreateToRegisteredHandlers()
    {
        using var mock = WasmoMock.Create();
        using var lambda = new AmazonLambdaClient(mock.Configure(new AmazonLambdaConfig()));
        using var apigw = new AmazonApiGatewayV2Client(mock.Configure(new AmazonApiGatewayV2Config()));
        var fn = await lambda.CreateFunctionAsync(new CreateFunctionRequest
        {
            FunctionName = "pets-v2",
            Runtime = Runtime.Dotnet8,
            Role = "arn:aws:iam::000000000000:role/lambda",
            Handler = "App::App.Function::Handler",
            Code = new FunctionCode { ZipFile = new MemoryStream(Encoding.UTF8.GetBytes("PK fake zip")) },
        });

        mock.RegisterFunction("pets-v2", (eventJson, _) =>
        {
            using var doc = JsonDocument.Parse(eventJson);
            var e = doc.RootElement;
            var version = e.GetProperty("version").GetString();
            var routeKey = e.GetProperty("routeKey").GetString();
            var rawPath = e.GetProperty("rawPath").GetString();
            var id = e.TryGetProperty("pathParameters", out var p) && p.ValueKind == JsonValueKind.Object && p.TryGetProperty("id", out var idEl)
                ? idEl.GetString()
                : "none";
            var env = e.TryGetProperty("stageVariables", out var sv) && sv.ValueKind == JsonValueKind.Object && sv.TryGetProperty("env", out var envEl)
                ? envEl.GetString()
                : "default";
            return JsonSerializer.Serialize(new
            {
                statusCode = 200,
                headers = new Dictionary<string, string> { ["x-handled"] = "v2" },
                body = JsonSerializer.Serialize(new { version, routeKey, rawPath, id, env }),
            });
        });

        var api = await apigw.CreateApiAsync(new CreateApiRequest
        {
            Name = "shop-http",
            ProtocolType = ProtocolType.HTTP,
        });
        var integration = await apigw.CreateIntegrationAsync(new CreateIntegrationRequest
        {
            ApiId = api.ApiId,
            IntegrationType = IntegrationType.AWS_PROXY,
            IntegrationUri = fn.FunctionArn,
            PayloadFormatVersion = "2.0",
        });
        await apigw.CreateRouteAsync(new CreateRouteRequest
        {
            ApiId = api.ApiId,
            RouteKey = "GET /pets/{id}",
            Target = $"integrations/{integration.IntegrationId}",
        });
        await apigw.CreateStageAsync(new CreateStageRequest
        {
            ApiId = api.ApiId,
            StageName = "prod",
            AutoDeploy = true,
            StageVariables = new Dictionary<string, string> { ["env"] = "live" },
        });

        using var http = new HttpClient(mock.Handler, disposeHandler: false);
        var baseUrl = $"https://{api.ApiId}.execute-api.us-east-1.amazonaws.com/prod";
        var res = await http.GetAsync(new Uri($"{baseUrl}/pets/42"));
        Assert.Equal(HttpStatusCode.OK, res.StatusCode);
        Assert.Equal("v2", res.Headers.GetValues("x-handled").Single());
        using (var parsed = JsonDocument.Parse(await res.Content.ReadAsStringAsync()))
        {
            Assert.Equal("2.0", parsed.RootElement.GetProperty("version").GetString());
            Assert.Equal("GET /pets/{id}", parsed.RootElement.GetProperty("routeKey").GetString());
            Assert.Equal("/prod/pets/42", parsed.RootElement.GetProperty("rawPath").GetString());
            Assert.Equal("42", parsed.RootElement.GetProperty("id").GetString());
            Assert.Equal("live", parsed.RootElement.GetProperty("env").GetString());
        }

        var missing = await http.GetAsync(new Uri($"{baseUrl}/unknown"));
        Assert.Equal(HttpStatusCode.NotFound, missing.StatusCode);
        Assert.Equal("{\"message\":\"Not Found\"}", await missing.Content.ReadAsStringAsync());

        var quick = await apigw.CreateApiAsync(new CreateApiRequest
        {
            Name = "quick-http",
            ProtocolType = ProtocolType.HTTP,
            Target = fn.FunctionArn,
        });
        var quickRes = await http.GetAsync(new Uri($"{quick.ApiEndpoint}/any/path"));
        Assert.Equal(HttpStatusCode.OK, quickRes.StatusCode);
        using var quickParsed = JsonDocument.Parse(await quickRes.Content.ReadAsStringAsync());
        Assert.Equal("$default", quickParsed.RootElement.GetProperty("routeKey").GetString());
        Assert.Equal("/any/path", quickParsed.RootElement.GetProperty("rawPath").GetString());
    }
}
