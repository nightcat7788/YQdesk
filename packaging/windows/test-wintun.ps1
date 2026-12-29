#Requires -Version 7.0
# Read-only by default. Only the isolated elevated lifecycle test creates a device.
function Test-YqWintun([string]$Dll, [switch]$CreateAdapter) {
    $file = Get-Item -LiteralPath $Dll
    $lock = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'gnb-win64.json') -Raw | ConvertFrom-Json
    if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint -or
        (Get-FileHash -LiteralPath $file.FullName).Hash -cne $lock.files.'wintun.dll') {
        throw 'Wintun DLL does not match the pinned build'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $file.FullName
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'WireGuard LLC') {
        throw 'Invalid Wintun publisher signature'
    }
    if (!('YqLab.Wintun' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
namespace YqLab {
    public static class Wintun {
        [UnmanagedFunctionPointer(CallingConvention.Winapi, SetLastError = true)]
        private delegate uint GetVersion();
        [UnmanagedFunctionPointer(CallingConvention.Winapi, CharSet = CharSet.Unicode, SetLastError = true)]
        private delegate IntPtr Create(string name, string type, IntPtr id);
        [UnmanagedFunctionPointer(CallingConvention.Winapi)]
        private delegate void Close(IntPtr adapter);

        public static uint Probe(string path, string name, Action inspect, out int error) {
            IntPtr module = NativeLibrary.Load(path, typeof(Wintun).Assembly,
                DllImportSearchPath.System32 | DllImportSearchPath.UseDllDirectoryForDependencies);
            try {
                var version = Marshal.GetDelegateForFunctionPointer<GetVersion>(
                    NativeLibrary.GetExport(module, "WintunGetRunningDriverVersion"));
                var create = Marshal.GetDelegateForFunctionPointer<Create>(
                    NativeLibrary.GetExport(module, "WintunCreateAdapter"));
                var close = Marshal.GetDelegateForFunctionPointer<Close>(
                    NativeLibrary.GetExport(module, "WintunCloseAdapter"));
                IntPtr adapter = IntPtr.Zero;
                try {
                    if (!String.IsNullOrEmpty(name)) {
                        adapter = create(name, "YQdeskLab", IntPtr.Zero);
                        if (adapter == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
                        inspect();
                    }
                    uint value = version();
                    error = value == 0 ? Marshal.GetLastWin32Error() : 0;
                    return value;
                } finally {
                    if (adapter != IntPtr.Zero) close(adapter);
                }
            } finally { NativeLibrary.Free(module); }
        }
    }
}
'@
    }
    $name = ''
    if ($CreateAdapter) {
        $name = 'YQtest-' + [guid]::NewGuid().ToString('N').Substring(0,8)
        if (Get-NetAdapter -IncludeHidden | Where-Object Name -eq $name) { throw 'Adapter name already in use' }
    }
    $inspect = [Action]{
        for ($i = 0; $i -lt 20; $i++) {
            $device = @(Get-NetAdapter -IncludeHidden | Where-Object Name -eq $name)
            if ($device.Count -eq 1 -and [IO.Path]::GetFileName($device[0].DriverFileName) -eq 'wintun.sys' -and
                $device[0].Status -in 'Up','Disconnected') { return }
            Start-Sleep -Milliseconds 250
        }
        throw 'Wintun test adapter not ready'
    }
    $win32 = 0
    $version = [YqLab.Wintun]::Probe($file.FullName, $name, $inspect, [ref]$win32)
    if ($CreateAdapter) {
        for ($i = 0; $i -lt 20; $i++) {
            $left = @(Get-NetAdapter -IncludeHidden | Where-Object Name -eq $name)
            if (!$left.Count) { break }
            Start-Sleep -Milliseconds 250
        }
        if ($left.Count) { throw 'Wintun test adapter still present after closing its handle' }
        if (!$version) { throw "No running Wintun driver (Win32 $win32)" }
    }
    [pscustomobject]@{
        signedDll = $true
        runningDriver = [bool]$version
        version = if ($version) { '{0}.{1}' -f ($version -shr 16), ($version -band 65535) }
        win32 = $win32
        adapterCycleVerified = [bool]$CreateAdapter
    }
}
