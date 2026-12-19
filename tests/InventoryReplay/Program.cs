using System.Buffers.Binary;
using System.Text;
using System.Text.Json;
using OpenGCC;

try
{
    if (args is ["self-test"])
    {
        await SelfTestAsync();
        return 0;
    }
    if (args is ["replay", var file])
    {
        Console.WriteLine((await ReadAsync(file)).Json());
        return 0;
    }
    if (args is ["compare", var before, var after])
    {
        var baseline = await ReadAsync(before);
        var current = await ReadAsync(after);
        Console.WriteLine(JsonSerializer.Serialize(baseline.Compare(current), new JsonSerializerOptions { WriteIndented = true }));
        return 0;
    }

    Console.Error.WriteLine("Usage: InventoryReplay self-test | replay <report.json> | compare <before.json> <after.json>");
    return 2;
}
catch (Exception error) when (error is IOException or UnauthorizedAccessException or JsonException or ArgumentException)
{
    Console.Error.WriteLine("Cannot read the snapshot. Check that the input is accessible JSON, schema Compatibility/1 or Diagnostics/3, at most 128 KiB.");
    return 1;
}

static async Task<PassiveReport> ReadAsync(string path)
{
    await using var stream = File.OpenRead(path);
    return await PassiveReport.ReadAsync(stream);
}

static async Task SelfTestAsync()
{
    int passed = 0;
    void Check(string name, bool condition)
    {
        if (!condition) throw new InvalidOperationException($"Failed: {name}");
        passed++;
        Console.WriteLine($"Passed: {name}");
    }

    var adapter = new { pci = 0x123410deu, subsystem = 1234u, luid = "test" };
    Check("PCI mapping", GraphicsSnapshot.Match(JsonSerializer.SerializeToElement(new[] { adapter }),adapter.pci,1234) == "test");
    Check("Duplicate adapter", GraphicsSnapshot.Match(JsonSerializer.SerializeToElement(new[] { adapter,adapter }),adapter.pci,1234) is null);
    Check("Different subsystem", GraphicsSnapshot.Match(JsonSerializer.SerializeToElement(new[] { adapter }),adapter.pci,1235) is null);
    Check("NVML errors remain distinct", GraphicsSnapshot.Error(3,false) != GraphicsSnapshot.Error(4,false));
    PassiveReport Example() => Load("""
        {
          "schema": "OpenGCC.Compatibility/1",
          "authorization": "all",
          "fields": {
            "manufacturer":"GIGABYTE", "model":"AORUS 5 SE", "sku":"RX5MSE", "board":"AORUS 5 SE",
            "bios":"FB0F", "cpu":"I7-12700H", "ecSmbios":"3.11", "ecCim":"3.11",
            "cimDimms":"32768/3200/3200;32768/3200/3200", "service":"absent"
          }
        }
        """);

    Check("reference identity is passive without service",
        Example().Candidate == "se4-reference" && Load(Example().Json())["service"] == "absent");
    Check("report or replay cannot grant authorization",
        JsonDocument.Parse(Example().Json()).RootElement.GetProperty("authorization").GetString() == "none");

    foreach (var (field, value, candidate) in new (string, string, string)[]
    {
        ("manufacturer", "AORUS", "unknown"),
        ("model", " AORUS 5 SE4 ", "se4-reference"),
        ("model", "AORUS 15 SE4", "unknown"),
        ("model", "AORUS 5 KE4", "ke4-unqualified"),
        ("model", "AORUS 5 XE4", "xe4-unqualified"),
        ("bios", "FB0E", "se4-unqualified"),
        ("board", "AORUS 5 XE4", "se4-unqualified"),
        ("ecSmbios", "255.255", "se4-unqualified"),
        ("ecCim", "3.10", "se4-unqualified"),
    })
    {
        var report = Example();
        report.Put(field, value);
        Check($"identity {field} = {value}", report.Candidate == candidate);
    }

    string changed = Example().Json().Replace("\"sku\": \"RX5MSE\"", "\"sku\": \"UNVERIFIED\"", StringComparison.Ordinal);
    Check("unrecognized SKU is missing and identity is unqualified", Load(changed).Candidate == "se4-unqualified");
    string duplicate = Example().Json().Replace("\"sku\": \"RX5MSE\"", "\"sku\": \"RX5MSE\", \"sku\": \"OTHER\"", StringComparison.Ordinal);
    Check("duplicate SKU is ambiguous", Load(duplicate).Candidate == "se4-unqualified");

    var before = Example();
    var after = Example();
    after.Put("cimDimms", "32768/3200/3200");
    Check("DIMM count changes preserve reference platform", before.Compare(after).Single().Field == "cimDimms" &&
        before.Candidate == after.Candidate);
    after.Put("bios", "FB0E");
    Check("firmware change is distinguished from memory change", before.Compare(after).Any(change => change.Field == "bios") &&
        after.Candidate != before.Candidate);

    const string privacy = """
        {
          "schema":"OpenGCC.Compatibility/1",
          "authorization":"bad-token",
          "fields":{
            "uuid":"29C47283-BF19-49C1-982E-0A16BF76F40D",
            "userName":"Alice Example",
            "bios":"secret-token",
            "model":"AORUS 5 SE4 Alice Example",
            "board":"C:\\Users\\Alice",
            "gpuPci":"VEN_ABCD&DEV_FFFF;PCI\\VEN_8086&DEV_1111\\serial-123",
            "hid":"VID_1044&PID_7A41;VID_0414&PID_1234\\secret-serial",
            "eventLog":"alice@example.test",
            "events":"whea/2026-01-03/17;System event raw message",
            "network":["SecretSSID","01-12-34-56-AA-FE"],
            "serialNumber":"secret-serial",
            "rawEdid":[35,99],
            "commandLine":"private program command",
            "processName":"PrivateProcess"
          }
        }
        """;
    string safe = Load(privacy).Json();
    Check("privacy allowlist keeps safe tokens and removes arbitrary fields and values",
        safe.Contains("VEN_ABCD", StringComparison.Ordinal) && safe.Contains("PID_7A41", StringComparison.Ordinal) &&
        safe.Contains("whea/2026-01-03/17", StringComparison.Ordinal) &&
        new[] { "29C47283", "Alice", "secret", "serial-123", "01-12-34", "rawEdid", "private program", "PrivateProcess",
            "raw message", "SecretSSID", "example.test", "bad-token" }.All(value => !safe.Contains(value, StringComparison.Ordinal)));
    Check("sanitized replay is stable", Load(safe).Json() == safe);

    var legacy = Load("""
        {"Schema":"OpenGCC.Diagnostics/3","Manufacturer":"Gigabyte","Model":"AORUS 5 SE","BIOS":"FB0F",
         "HardwareService":{"State":"Running","StartName":"secret-sid"},
         "FirmwareSnapshot":{"FanCurve":[{"Temperature":75,"Duty":226}],"ReadError":"private-path"}}
        """);
    Check("legacy report projects common passive fields",
        legacy["provider"] == "legacy" && legacy["service"] == "running" && legacy["model"] == "AORUS 5 SE" &&
        !legacy.Json().Contains("secret-sid", StringComparison.Ordinal) && !legacy.Json().Contains("private-path", StringComparison.Ordinal));

    foreach (string input in new[] { "null", "{\"schema\":\"OpenGCC.Compatibility/99\"}", "{\"fields\":", "{\"fields\":[]}" })
    {
        using var rejected = new MemoryStream(Encoding.UTF8.GetBytes(input));
        try { _ = await PassiveReport.ReadAsync(rejected); }
        catch (InvalidDataException) { Check("malformed or unsupported schema is rejected", true); continue; }
        Check("malformed or unsupported schema is rejected", false);
    }

    using var oversized = new MemoryStream(new byte[PassiveReport.MaximumBytes + 1]);
    try { _ = await PassiveReport.ReadAsync(oversized); Check("oversized file is rejected", false); }
    catch (InvalidDataException) { Check("oversized file is rejected", true); }

    byte[] table = SyntheticSmbios(3, 11);
    var hardware = new PassiveReport();
    PassiveInventory.DecodeSmbios(table, hardware);
    Check("SMBIOS Type 0 EC and 32 GiB Type 17 module",
        hardware["ecSmbios"] == "3.11" && hardware["smbiosDimms"] == "32768/3200/2933");

    var unknown = new PassiveReport();
    PassiveInventory.DecodeSmbios(SyntheticSmbios(255, 255), unknown);
    Check("EC 0xFF stays unknown", unknown["ecSmbios"] is null && unknown["smbiosDimms"] is not null);

    var truncated = new PassiveReport();
    PassiveInventory.DecodeSmbios(table.AsSpan(0, table.Length - 1), truncated);
    Check("truncated firmware table stays unknown", truncated["ecSmbios"] is null && truncated["smbiosDimms"] is null);

    Console.WriteLine($"{passed} inventory checks passed.");
}

static PassiveReport Load(string json) => PassiveReport.Replay(Encoding.UTF8.GetBytes(json));

static byte[] SyntheticSmbios(byte ecMajor, byte ecMinor)
{
    byte[] type0 = new byte[26];
    type0[1] = 24;
    type0[22] = ecMajor;
    type0[23] = ecMinor;

    byte[] type17 = new byte[36];
    type17[0] = 17;
    type17[1] = 34;
    BinaryPrimitives.WriteUInt16LittleEndian(type17.AsSpan(0x0C), 0x7fff);
    BinaryPrimitives.WriteUInt32LittleEndian(type17.AsSpan(0x1C), 32768);
    BinaryPrimitives.WriteUInt16LittleEndian(type17.AsSpan(0x15), 3200);
    BinaryPrimitives.WriteUInt16LittleEndian(type17.AsSpan(0x20), 2933);

    byte[] end = [127, 4, 0, 0, 0, 0];
    byte[] header = new byte[8];
    BinaryPrimitives.WriteInt32LittleEndian(header.AsSpan(4), type0.Length + type17.Length + end.Length);
    return [.. header, .. type0, .. type17, .. end];
}