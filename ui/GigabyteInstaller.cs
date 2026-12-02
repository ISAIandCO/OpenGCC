using System.Diagnostics;
using System.IO.Compression;
using System.Net;
using System.Net.Http;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace OpenGCC;

internal static class GigabyteInstaller
{
    private const long MaximumPackageBytes = 2L * 1024 * 1024 * 1024;
    private const string Publisher = "GIGA-BYTE TECHNOLOGY CO., LTD.";
    private const string DragonPublisher = "Realtek Semiconductor Corp.";
    private const string DragonDigest = "F1785198E5A04E0DBC3E11F8C57E4A7E0A6E520866EC7FB2EF79E270D1CA8F14";
    internal static readonly Uri DragonPackage = new("https://download.gigabyte.com/FileList/Driver/nb-driver-64bit-win11-dchu-dragon-6.12.3101.4.zip");
    private static readonly Guid Authenticode = new("00AAC56B-CD44-11D0-8CC2-00C04FC295EE");
    private static readonly HttpClient Downloads = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
    {
        Timeout = Timeout.InfiniteTimeSpan
    };

    internal static bool IsOfficialDownload(Uri url)
    {
        if (IsDragonPackage(url)) return true;
        if (!url.IsAbsoluteUri || url.Scheme != Uri.UriSchemeHttps || !url.IsDefaultPort ||
            url.UserInfo.Length != 0 || url.Query.Length != 0 || url.Fragment.Length != 0)
            return false;

        var path = Uri.UnescapeDataString(url.AbsolutePath);
        if (path.Contains('\\') || path.Contains('%') || path.Any(char.IsControl) ||
            path.Split('/').Any(part => part is "." or "..") ||
            url.AbsolutePath.Contains("%2f", StringComparison.OrdinalIgnoreCase))
            return false;

        return (url.IdnHost is "mb.download.gigabyte.com" or "download.gigabyte.com" &&
                path.StartsWith("/FileList/Swhttp/LiveUpdate4/GCC/", StringComparison.OrdinalIgnoreCase)) ||
            (url.IdnHost == "driverupdate.gigabytenb.com" &&
                path.StartsWith("/base3/GCCDB/", StringComparison.OrdinalIgnoreCase));
    }

    internal static bool CanInstall(Uri package) =>
        IsOfficialDownload(package) && (IsDragonPackage(package) || PackageExtension(package) is ".exe" or ".msi");

    internal static async Task InstallAsync(Uri package, string? sha256 = null, IProgress<double>? progress = null,
        CancellationToken cancellationToken = default)
    {
        if (!CanInstall(package))
            throw new InvalidDataException("This URL is not an approved GIGABYTE installer.");
        if (sha256 is not null && (sha256.Length != 64 || !sha256.All(Uri.IsHexDigit)))
            throw new InvalidDataException("The GIGABYTE catalog contains an invalid installer SHA-256.");

        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        deadline.CancelAfter(TimeSpan.FromMinutes(15));
        var token = deadline.Token;
        var folder = Directory.CreateTempSubdirectory("OpenGCC-Gigabyte-").FullName;
        var path = Path.Combine(folder, "Setup" + PackageExtension(package));
        bool dragon = IsDragonPackage(package);
        try
        {
            using (var response = await OpenPackageAsync(package, token).ConfigureAwait(false))
            {
                var size = response.Content.Headers.ContentLength;
                if (size is <= 0 or > MaximumPackageBytes)
                    throw new InvalidDataException("The GIGABYTE installer has an invalid download size.");

                await using var source = await response.Content.ReadAsStreamAsync(token).ConfigureAwait(false);
                await using var output = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None,
                    bufferSize: 64 * 1024, FileOptions.Asynchronous);
                var buffer = new byte[128 * 1024];
                long received = 0;
                int lastPercent = -1;
                int count;
                while ((count = await source.ReadAsync(buffer, token).ConfigureAwait(false)) != 0)
                {
                    received += count;
                    if (received > MaximumPackageBytes || received > size)
                        throw new InvalidDataException("The GIGABYTE installer exceeded its permitted size.");
                    await output.WriteAsync(buffer.AsMemory(0, count), token).ConfigureAwait(false);
                    if (size is > 0)
                    {
                        int percent = (int)(100 * received / size.Value);
                        if (percent != lastPercent) progress?.Report(percent / 100d);
                        lastPercent = percent;
                    }
                }
                if (received == 0 || (size.HasValue && received != size.Value))
                    throw new InvalidDataException("The GIGABYTE installer download is incomplete.");
            }

            var setup = dragon ? await ExtractDragonSetupAsync(path, folder, token).ConfigureAwait(false) : path;
            await File.WriteAllTextAsync(setup + ":Zone.Identifier", "[ZoneTransfer]\r\nZoneId=3\r\n", token)
                .ConfigureAwait(false);
            await using var installer = File.Open(setup, FileMode.Open, FileAccess.Read, FileShare.Read);
            if (!dragon && sha256 is not null) await VerifyHashAsync(installer, sha256, token).ConfigureAwait(false);

            await Task.Run(() => VerifyPublisher(setup, installer, dragon ? DragonPublisher : Publisher), token).ConfigureAwait(false);
            token.ThrowIfCancellationRequested();
            using var process = Process.Start(new ProcessStartInfo(setup)
            {
                WorkingDirectory = Path.GetDirectoryName(setup)!,
                UseShellExecute = true
            }) ?? throw new IOException("Windows did not return an installer process.");
            await process.WaitForExitAsync().ConfigureAwait(false);
            if (process.ExitCode is not (0 or 1641 or 3010))
                throw new InvalidOperationException($"Installer exited with code {process.ExitCode}.");
        }
        finally
        {
            try
            {
                Directory.Delete(folder, recursive: true);
            }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    private static bool IsDragonPackage(Uri url) =>
        url.IsAbsoluteUri && url.AbsoluteUri.Equals(DragonPackage.AbsoluteUri, StringComparison.Ordinal);

    private static string PackageExtension(Uri package) => Path.GetExtension(package.AbsolutePath).ToLowerInvariant();

    private static async Task<string> ExtractDragonSetupAsync(string path, string folder, CancellationToken token)
    {
        var destination = Path.Combine(folder, "Dragon");
        await using var downloaded = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        await VerifyHashAsync(downloaded, DragonDigest, token).ConfigureAwait(false);
        using var archive = new ZipArchive(downloaded, ZipArchiveMode.Read);
        archive.ExtractToDirectory(destination);
        return Path.Combine(destination, "setup.exe");
    }

    private static async Task VerifyHashAsync(FileStream file, string sha256, CancellationToken token)
    {
        var actual = await SHA256.HashDataAsync(file, token).ConfigureAwait(false);
        if (!actual.AsSpan().SequenceEqual(Convert.FromHexString(sha256)))
            throw new InvalidDataException("The GIGABYTE package failed its SHA-256 check.");
        file.Position = 0;
    }

    private static async Task<HttpResponseMessage> OpenPackageAsync(Uri package, CancellationToken token)
    {
        string extension = PackageExtension(package);
        for (int redirects = 0; redirects <= 3; redirects++)
        {
            var response = await Downloads.GetAsync(package, HttpCompletionOption.ResponseHeadersRead, token)
                .ConfigureAwait(false);
            if (response.StatusCode == HttpStatusCode.OK)
                return response;

            var status = response.StatusCode;
            var location = response.Headers.Location;
            response.Dispose();
            if ((int)status is not (301 or 302 or 303 or 307 or 308))
                throw new HttpRequestException($"GIGABYTE installer download failed (HTTP {(int)status}).");
            if (location is null || !Uri.TryCreate(package, location, out var next) ||
                !CanInstall(next) || PackageExtension(next) != extension)
                throw new InvalidDataException("GIGABYTE redirected the installer to an unapproved URL.");
            package = next;
        }
        throw new HttpRequestException("The GIGABYTE installer exceeded the redirect limit.");
    }

    private static void VerifyPublisher(string path, FileStream installer, string publisher)
    {
        var pathPointer = Marshal.StringToHGlobalUni(path);
        var filePointer = Marshal.AllocHGlobal(Marshal.SizeOf<TrustFile>());
        var data = new TrustData
        {
            Size = (uint)Marshal.SizeOf<TrustData>(),
            UiChoice = 2, // WTD_UI_NONE
            RevocationChecks = 1, // WTD_REVOKE_WHOLECHAIN
            UnionChoice = 1, // WTD_CHOICE_FILE
            File = filePointer,
            StateAction = 1, // WTD_STATEACTION_VERIFY
            Flags = 0x80 | 0x4000 // WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_MOTW
        };
        try
        {
            Marshal.StructureToPtr(new TrustFile
            {
                Size = (uint)Marshal.SizeOf<TrustFile>(),
                Path = pathPointer,
                Handle = installer.SafeFileHandle.DangerousGetHandle()
            }, filePointer, false);

            int trust = WinVerifyTrust(new IntPtr(-1), Authenticode, ref data);
            if (trust != 0)
                throw new InvalidDataException($"Windows rejected the GIGABYTE installer signature (0x{trust:X8}).");

            var provider = WTHelperProvDataFromStateData(data.State);
            var signer = provider == IntPtr.Zero ? IntPtr.Zero : WTHelperGetProvSignerFromChain(provider, 0, false, 0);
            var certificate = signer == IntPtr.Zero ? IntPtr.Zero : WTHelperGetProvCertFromChain(signer, 0);
            var context = certificate == IntPtr.Zero ? IntPtr.Zero : Marshal.PtrToStructure<TrustCertificate>(certificate).Context;
            if (context == IntPtr.Zero)
                throw new InvalidDataException("Windows could not identify the verified installer publisher.");

            using var signedBy = new X509Certificate2(context);
            if (!publisher.Equals(signedBy.GetNameInfo(X509NameType.SimpleName, false), StringComparison.OrdinalIgnoreCase))
                throw new InvalidDataException("The downloaded installer is signed by a different publisher.");
        }
        finally
        {
            if (data.State != IntPtr.Zero)
            {
                data.StateAction = 2; // WTD_STATEACTION_CLOSE
                _ = WinVerifyTrust(new IntPtr(-1), Authenticode, ref data);
            }
            Marshal.FreeHGlobal(filePointer);
            Marshal.FreeHGlobal(pathPointer);
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustFile
    {
        internal uint Size;
        internal IntPtr Path, Handle, KnownSubject;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustData
    {
        internal uint Size;
        internal IntPtr PolicyData, SipData;
        internal uint UiChoice, RevocationChecks, UnionChoice;
        internal IntPtr File;
        internal uint StateAction;
        internal IntPtr State, UrlReference;
        internal uint Flags, UiContext;
        internal IntPtr SignatureSettings;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustCertificate
    {
        internal uint Size;
        internal IntPtr Context;
    }

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern int WinVerifyTrust(IntPtr window, in Guid action, ref TrustData data);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperProvDataFromStateData(IntPtr state);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperGetProvSignerFromChain(IntPtr provider, uint signer,
        [MarshalAs(UnmanagedType.Bool)] bool counterSigner, uint counterSignerIndex);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperGetProvCertFromChain(IntPtr signer, uint certificate);
}
