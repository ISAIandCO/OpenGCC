using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text;
using System.Text.Json;

namespace OpenGCC;

internal sealed class Backend
{
    private readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> pending = new();
    private readonly SemaphoreSlim writer = new(1);
    private Process? process;
    private long nextId;

    public event Action<string, JsonElement>? Notification;

    public void Start(bool smoke)
    {
        string path = Path.Combine(AppContext.BaseDirectory, "OpenGCC.Backend.exe");
        var start = new ProcessStartInfo(path)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            StandardInputEncoding = new UTF8Encoding(false),
            StandardOutputEncoding = Encoding.UTF8
        };
        start.ArgumentList.Add("--bridge");
        if (smoke) start.ArgumentList.Add("--smoke-test");
        process = Process.Start(start) ?? throw new InvalidOperationException("Hardware backend did not start.");
        _ = ReadAsync(process);
    }

    private async Task ReadAsync(Process child)
    {
        try
        {
            while (await child.StandardOutput.ReadLineAsync().ConfigureAwait(false) is { } line)
            {
                using var document = JsonDocument.Parse(line);
                var payload = document.RootElement;
                if (payload.Property("id") is { ValueKind: JsonValueKind.Number } id &&
                    pending.TryRemove(id.GetInt64(), out var answer))
                {
                    if (payload.Text("error") is { } error)
                        answer.TrySetException(new InvalidOperationException(error));
                    else
                        answer.TrySetResult(payload.Property("data").CloneSafe());
                }
                else if (payload.Text("event") is { } kind)
                {
                    Notification?.Invoke(kind, (kind == "error" ? payload.Property("error") : payload.Property("data")).CloneSafe());
                }
            }
        }
        catch (Exception error) when (error is IOException or JsonException or ObjectDisposedException)
        {
            Notification?.Invoke("error", JsonSerializer.SerializeToElement(error.Message));
        }
        finally
        {
            foreach (var item in pending)
                if (pending.TryRemove(item.Key, out var answer))
                    answer.TrySetException(new InvalidOperationException("Hardware backend stopped."));
            Notification?.Invoke("exit", default);
        }
    }

    public async Task<JsonElement> CallAsync(string op, object? value = null)
    {
        var child = process ?? throw new InvalidOperationException("Hardware backend is unavailable.");
        long id = Interlocked.Increment(ref nextId);
        var answer = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        pending[id] = answer;
        try
        {
            await writer.WaitAsync().ConfigureAwait(false);
            try
            {
                await child.StandardInput.WriteLineAsync(JsonSerializer.Serialize(new { id, op, value })).ConfigureAwait(false);
                await child.StandardInput.FlushAsync().ConfigureAwait(false);
            }
            finally
            {
                writer.Release();
            }
            return await answer.Task.WaitAsync(TimeSpan.FromSeconds(op is "curveSet" or "quit" ? 45 : 20)).ConfigureAwait(false);
        }
        finally
        {
            pending.TryRemove(id, out _);
        }
    }

    public async Task StopAsync()
    {
        var child = process;
        if (child is null) return;
        try
        {
            if (!child.HasExited) await CallAsync("quit");
        }
        finally
        {
            process = null;
            child.StandardInput.Close();
            child.Dispose();
        }
    }
}

internal static class Json
{
    public static JsonElement Property(this JsonElement value, string name) =>
        value.ValueKind == JsonValueKind.Object && value.TryGetProperty(name, out var property) ? property : default;

    public static string? Text(this JsonElement value, string name) => value.Property(name).String();
    public static string? String(this JsonElement value) => value.ValueKind == JsonValueKind.String ? value.GetString() : null;
    public static int? Number(this JsonElement value, string name) =>
        value.Property(name) is { ValueKind: JsonValueKind.Number } number && number.TryGetInt32(out int result) ? result : null;

    public static bool? Flag(this JsonElement value, string name) => value.Property(name).ValueKind switch
    {
        JsonValueKind.True => true,
        JsonValueKind.False => false,
        _ => null
    };

    public static JsonElement CloneSafe(this JsonElement value) => value.ValueKind == JsonValueKind.Undefined ? default : value.Clone();
}
