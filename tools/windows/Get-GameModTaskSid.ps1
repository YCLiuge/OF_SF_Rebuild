#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateRange(1, 2147483647)][int]$GameProcessId,
    [Parameter(Mandatory)][string]$GameExe
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not ('Ofsf.GameTaskToken' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;

namespace Ofsf
{
    public static class GameTaskToken
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct SidAttributes
        {
            public IntPtr Sid;
            public uint Attributes;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct TokenGroups
        {
            public uint Count;
            public SidAttributes First;
        }

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr OpenProcess(uint rights, bool inheritHandle, int processId);
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr handle);
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern bool QueryFullProcessImageName(IntPtr process, int flags, StringBuilder path, ref int length);
        [DllImport("advapi32.dll", SetLastError = true)]
        private static extern bool OpenProcessToken(IntPtr process, uint rights, out IntPtr token);
        [DllImport("advapi32.dll", SetLastError = true)]
        private static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr buffer, int size, out int required);

        private static Win32Exception LastError()
        {
            return new Win32Exception(Marshal.GetLastWin32Error());
        }

        private static IntPtr ReadToken(IntPtr token, int kind)
        {
            int bytes;
            GetTokenInformation(token, kind, IntPtr.Zero, 0, out bytes);
            if (bytes <= 0) throw LastError();
            IntPtr buffer = Marshal.AllocHGlobal(bytes);
            if (GetTokenInformation(token, kind, buffer, bytes, out bytes)) return buffer;
            Win32Exception error = LastError();
            Marshal.FreeHGlobal(buffer);
            throw error;
        }

        public static string TaskSid(int processId, string expectedImage)
        {
            IntPtr process = OpenProcess(0x1000, false, processId);
            if (process == IntPtr.Zero) throw LastError();
            try
            {
                var path = new StringBuilder(32768);
                int length = path.Capacity;
                if (!QueryFullProcessImageName(process, 0, path, ref length)) throw LastError();
                if (!String.Equals(path.ToString(), expectedImage, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("The PID does not point to the expected Game image: " + path);
                IntPtr token;
                if (!OpenProcessToken(process, 8, out token)) throw LastError();
                try
                {
                    IntPtr user = ReadToken(token, 1);
                    try
                    {
                        if (new SecurityIdentifier(Marshal.ReadIntPtr(user)).Value != "S-1-5-19")
                            throw new InvalidOperationException("The existing Game process does not run as LocalService.");
                    }
                    finally { Marshal.FreeHGlobal(user); }

                    IntPtr groups = ReadToken(token, 2);
                    try
                    {
                        int count = Marshal.ReadInt32(groups);
                        int start = Marshal.OffsetOf(typeof(TokenGroups), "First").ToInt32();
                        int stride = Marshal.SizeOf(typeof(SidAttributes));
                        string result = null;
                        for (int index = 0; index < count; index++)
                        {
                            var group = (SidAttributes)Marshal.PtrToStructure(
                                IntPtr.Add(groups, start + index * stride), typeof(SidAttributes));
                            if ((group.Attributes & 0x14) != 0x04) continue;
                            var sid = new SecurityIdentifier(group.Sid).Value;
                            if (!sid.StartsWith("S-1-5-87-", StringComparison.Ordinal)) continue;
                            if (result != null) throw new InvalidOperationException("Multiple enabled task SIDs exist in the Game token.");
                            result = sid;
                        }
                        if (result == null) throw new InvalidOperationException("No enabled Task Scheduler SID was found in the Game token.");
                        return result;
                    }
                    finally { Marshal.FreeHGlobal(groups); }
                }
                finally { CloseHandle(token); }
            }
            finally { CloseHandle(process); }
        }
    }
}
'@
}

$image = (Get-Item -LiteralPath $GameExe).FullName
[Ofsf.GameTaskToken]::TaskSid($GameProcessId, $image)
