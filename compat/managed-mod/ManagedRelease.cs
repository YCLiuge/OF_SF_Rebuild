using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;

namespace Ofsf.ManagedMod
{
    internal sealed record ReleaseItem(string Path, string Kind, string Sha256, int Size, string? Module, int Priority)
    {
        internal byte[] VerifyAndRead()
        {
            using var input = File.OpenRead(Path);
            if (input.Length != Size) throw new InvalidDataException("Managed object length mismatch.");
            var bytes = new byte[Size];
            int read = 0;
            while (read < bytes.Length)
            {
                int count = input.Read(bytes, read, bytes.Length - read);
                if (count == 0) throw new EndOfStreamException();
                read += count;
            }
            if (!CryptographicOperations.FixedTimeEquals(Convert.FromHexString(Sha256), SHA256.HashData(bytes)))
                throw new InvalidDataException("Managed object digest mismatch.");
            return bytes;
        }

        internal void Verify()
        {
            using var input = File.OpenRead(Path);
            if (input.Length != Size) throw new InvalidDataException("Managed object length mismatch.");
            using var sha = SHA256.Create();
            if (!CryptographicOperations.FixedTimeEquals(Convert.FromHexString(Sha256), sha.ComputeHash(input)))
                throw new InvalidDataException("Managed object digest mismatch.");
        }
    }

    internal sealed class ManagedRelease
    {
        internal const string Abi = "overfield-melon-net6-1ff9d52-ofsf-v1";
        private const int MetadataLimit = 1024 * 1024;
        private const int ObjectLimit = 128 * 1024 * 1024;
        internal ReleaseItem[] Modules { get; }
        internal string Id { get; }

        private ManagedRelease(string id, ReleaseItem[] modules)
        {
            Id = id;
            Modules = modules;
        }

        internal static ManagedRelease Read(string root, string realm, string channel, string manifestHash,
            string publicKey, string hostFile)
        {
            if (!Path.IsPathFullyQualified(root)) throw new InvalidDataException("Managed release root must be absolute.");
            root = PhysicalPath(root, directory: true);
            for (var parent = new DirectoryInfo(root); parent != null; parent = parent.Parent)
                if ((parent.Attributes & FileAttributes.ReparsePoint) != 0)
                    throw new InvalidDataException("Managed release root traverses a reparse point.");
            var manifest = ReadBounded(Resolve(root, "manifest.json"), MetadataLimit);
            if (!CryptographicOperations.FixedTimeEquals(Hex(manifestHash, 64), SHA256.HashData(manifest)))
                throw new InvalidDataException("Managed release was not the launcher's selected generation.");
            var signed = Hex(System.Text.Encoding.ASCII.GetString(ReadBounded(Resolve(root, "manifest.sig"), 256)).Trim(), 128);
            byte[] key = Hex(publicKey, 130);
            if (key[0] != 4) throw new InvalidDataException("Invalid managed P-256 key.");
            using var validator = ECDsa.Create(new ECParameters
            {
                Curve = ECCurve.NamedCurves.nistP256,
                Q = new ECPoint { X = key[1..33], Y = key[33..] },
            });
            if (!validator.VerifyData(manifest, signed, HashAlgorithmName.SHA256,
                    DSASignatureFormat.IeeeP1363FixedFieldConcatenation))
                throw new InvalidDataException("Managed release signature did not verify.");

            using var json = JsonDocument.Parse(manifest);
            var body = json.RootElement;
            RequireUnique(body);
            long issued = body.GetProperty("issued_at").GetInt64();
            long expires = body.GetProperty("expires_at").GetInt64();
            long sequence = body.GetProperty("sequence").GetInt64();
            if (body.GetProperty("schema").GetInt32() != 1 || Text(body, "host_abi") != Abi
                || Text(body, "realm") != Proto.Id(realm) || Text(body, "channel") != Proto.Id(channel)
                || sequence is < 1 or > 9007199254740991 || expires <= issued
                || issued > DateTimeOffset.UtcNow.ToUnixTimeSeconds() + 300)
                throw new InvalidDataException("Managed release metadata did not match the selected launch.");
            string id = Proto.Id(Text(body, "release_id"));
            var set = body.GetProperty("objects");
            if (set.GetArrayLength() is < 1 or > 512) throw new InvalidDataException("Invalid managed release object list.");
            var paths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            var modules = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            var items = new List<ReleaseItem>();
            foreach (var entry in set.EnumerateArray())
            {
                RequireUnique(entry);
                string relative = Text(entry, "path");
                string path = Resolve(root, relative);
                if (!paths.Add(path)) throw new InvalidDataException("Duplicate managed release path.");
                string hash = Text(entry, "sha256");
                _ = Hex(hash, 64);
                int size = entry.GetProperty("size").GetInt32();
                if (size is < 0 or > ObjectLimit) throw new InvalidDataException("Managed object length exceeds limit.");
                string kind = Text(entry, "type");
                string? module = null;
                int priority = 100;
                if (kind == "module")
                {
                    if (!relative.StartsWith("ManagedModules/", StringComparison.Ordinal)
                        || !relative.EndsWith(".dll", StringComparison.OrdinalIgnoreCase)
                        || size == 0)
                        throw new InvalidDataException("Managed logic must be under ManagedModules.");
                    module = Proto.Id(Text(entry, "module_id"));
                    if (!modules.Add(module)) throw new InvalidDataException("Duplicate managed module ID.");
                    if (entry.TryGetProperty("priority", out var order)) priority = order.GetInt32();
                }
                else if (kind != "data" && kind != "media" && kind != "host")
                    throw new InvalidDataException("Unexpected managed object type.");
                items.Add(new(path, kind, hash, size, module, priority));
            }
            var hosts = items.Where(item => item.Kind == "host").ToArray();
            var openedHost = PhysicalPath(hostFile, directory: false);
            if (hosts.Length != 1 || !SameWindowsPath(Resolve(root, "Mods/mod.dll"), openedHost)
                || !SameWindowsPath(hosts[0].Path, openedHost) || !items.Any(item => item.Module == "logic_main"))
                throw new InvalidDataException("Managed host or base logic does not match the signed release.");
            foreach (var item in items) item.Verify();
            return new(id, items.Where(item => item.Kind == "module")
                .OrderBy(item => item.Priority).ThenBy(item => item.Module, StringComparer.Ordinal).ToArray());
        }

        private static bool SameWindowsPath(string left, string right) =>
            StringComparer.OrdinalIgnoreCase.Equals(left, right);

        private static string PhysicalPath(string path, bool directory)
        {
            if (!Path.IsPathFullyQualified(path))
                throw new InvalidDataException("Invalid absolute managed path.");
            if (!OperatingSystem.IsWindows())
                return Path.GetFullPath(path);
            // The Launcher may use a local junction or an 8.3 alias for Unity.
            // Compare the final on-disk objects before following any manifest paths.
            const uint ShareAll = 7;
            const uint OpenExisting = 3;
            const uint BackupSemantics = 0x02000000;
            using var handle = CreateFileW(path, 0, ShareAll, IntPtr.Zero, OpenExisting,
                directory ? BackupSemantics : 0, IntPtr.Zero);
            if (handle.IsInvalid)
                throw new IOException("Could not open managed path for validation.");
            var output = new StringBuilder(32768);
            uint count = GetFinalPathNameByHandleW(handle, output, (uint)output.Capacity, 0);
            if (count == 0 || count >= output.Capacity)
                throw new IOException("Could not resolve managed path for validation.");
            string actual = output.ToString();
            if (actual.Length < 7 || !actual.StartsWith(@"\\?\", StringComparison.Ordinal) || actual[5] != ':')
                throw new InvalidDataException("Managed paths must stay on a local drive.");
            return actual[4..];
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr attributes,
            uint disposition, uint flags, IntPtr template);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, StringBuilder path, uint length,
            uint flags);

        private static void RequireUnique(JsonElement obj)
        {
            var names = new HashSet<string>(StringComparer.Ordinal);
            foreach (var property in obj.EnumerateObject())
                if (!names.Add(property.Name)) throw new InvalidDataException("Duplicate managed manifest field.");
        }

        private static string Text(JsonElement value, string name) =>
            value.GetProperty(name).GetString() ?? throw new InvalidDataException("Missing managed manifest field.");

        private static byte[] Hex(string value, int length)
        {
            if (value.Length != length || !value.All(c => c is >= '0' and <= '9' or >= 'a' and <= 'f'))
                throw new InvalidDataException("Expected lower-case hexadecimal release field.");
            return Convert.FromHexString(value);
        }

        private static byte[] ReadBounded(string path, int max)
        {
            using var file = File.OpenRead(path);
            if (file.Length is < 1 || file.Length > max) throw new InvalidDataException("Managed release metadata exceeds limit.");
            using var data = new MemoryStream((int)file.Length);
            file.CopyTo(data);
            return data.ToArray();
        }

        private static string Resolve(string root, string relative)
        {
            var current = root;
            foreach (var segment in relative.Split('/'))
            {
                if (segment.EndsWith(".", StringComparison.Ordinal)) throw new InvalidDataException("Unsafe managed path.");
                _ = Proto.Id(segment);
                var stem = segment.Split('.')[0].ToUpperInvariant();
                if (stem is "AUX" or "NUL" or "PRN" or "CON" || stem.Length == 4
                    && (stem.StartsWith("COM", StringComparison.Ordinal) || stem.StartsWith("LPT", StringComparison.Ordinal))
                    && stem[3] is >= '1' and <= '9')
                    throw new InvalidDataException("Unsafe managed path.");
                current = Path.Combine(current, segment);
                if ((File.GetAttributes(current) & FileAttributes.ReparsePoint) != 0)
                    throw new InvalidDataException("Managed release path traverses a reparse point.");
            }
            if ((File.GetAttributes(root) & FileAttributes.ReparsePoint) != 0)
                throw new InvalidDataException("Managed release root is a reparse point.");
            return current;
        }
    }
}

