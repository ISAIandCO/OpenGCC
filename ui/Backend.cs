using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text;
using System.Text.Json;

namespace OpenGCC;

internal sealed class Backend
{
    private readonly ConcurrentDictionary<long, (Process Child, TaskCompletionSource<JsonElement> Answer)> pending = new();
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
        start.ArgumentList.Add("--bridge-v3");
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
                    pending.TryRemove(id.GetInt64(), out var request))
                {
                    if (payload.Text("error") is { } error)
                        request.Answer.TrySetException(new InvalidOperationException(error));
                    else
                        request.Answer.TrySetResult(payload.Property("data").CloneSafe());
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
            bool active = Interlocked.CompareExchange(ref process, null, child) == child;
            foreach (var item in pending)
                if (item.Value.Child == child && pending.TryRemove(item.Key, out var request))
                    request.Answer.TrySetException(new InvalidOperationException("Hardware backend stopped."));
            if (active)
            {
                Close(child);
                Notification?.Invoke("exit", default);
            }
        }
    }

    public async Task<JsonElement> CallAsync(string op, object? value = null)
    {
        var child = process ?? throw new InvalidOperationException("Hardware backend is unavailable.");
        long id = Interlocked.Increment(ref nextId);
        var answer = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        pending[id] = (child, answer);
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
            if (Interlocked.CompareExchange(ref process, null, child) == child)
            {
                Close(child);
            }
        }
    }

    private static void Close(Process child)
    {
        try { child.StandardInput.Close(); }
        catch (IOException) { }
        finally { child.Dispose(); }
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
