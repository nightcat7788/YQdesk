#Requires -Version 5.1
# Check the primary shell icon of a runner or setup EXE without executing it.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ExePath,
    [string]$IconPath = (Join-Path $PSScriptRoot '../../app_flutter/windows/runner/resources/app_icon.ico')
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not ('YqdeskIconResources' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

public static class YqdeskIconResources {
    private delegate bool EnumName(IntPtr file, IntPtr type, IntPtr name, IntPtr context);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryEx(string path, IntPtr file, uint flags);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool FreeLibrary(IntPtr file);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool EnumResourceNamesW(IntPtr file, IntPtr type, EnumName callback, IntPtr context);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr FindResourceW(IntPtr file, IntPtr name, IntPtr type);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern int SizeofResource(IntPtr file, IntPtr resource);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LoadResource(IntPtr file, IntPtr resource);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LockResource(IntPtr data);

    private static byte[] Read(IntPtr file, IntPtr resource) {
        if (resource == IntPtr.Zero) throw new Win32Exception();
        var bytes = new byte[SizeofResource(file, resource)];
        IntPtr address = LockResource(LoadResource(file, resource));
        if (address == IntPtr.Zero || bytes.Length == 0) throw new Win32Exception();
        Marshal.Copy(address, bytes, 0, bytes.Length);
        return bytes;
    }

    public static int Verify(string path, byte[] ico) {
        // LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE does not load code or dependencies.
        IntPtr file = LoadLibraryEx(path, IntPtr.Zero, 0x40);
        if (file == IntPtr.Zero) throw new Win32Exception();
        try {
            // Index zero is the icon used for shortcuts. Inno Setup can also
            // carry other groups, so do not accept matches in secondary groups.
            IntPtr primary = IntPtr.Zero;
            EnumResourceNamesW(file, (IntPtr)14, delegate(IntPtr f, IntPtr t, IntPtr n, IntPtr ctx) {
                primary = FindResourceW(f, n, t); // RT_GROUP_ICON
                return false;
            }, IntPtr.Zero);
            byte[] group = Read(file, primary);
            int count = BitConverter.ToUInt16(ico, 4);
            if (count == 0 || BitConverter.ToUInt32(ico, 0) != 0x10000 ||
                group.Length != 6 + 14 * count || !group.Take(6).SequenceEqual(ico.Take(6)))
                throw new InvalidDataException("Expected " + count + " icon frames in " + path);

            // Each ICO entry has a 4-byte offset in place of the PE's 2-byte
            // RT_ICON id. Compare the other 12 bytes and the full image payload.
            for (int i = 0; i < count; ++i) {
                int src = 6 + 16 * i;
                int dst = 6 + 14 * i;
                int size = ico[src] == 0 ? 256 : ico[src];
                int offset = BitConverter.ToInt32(ico, src + 12);
                int id = BitConverter.ToUInt16(group, dst + 12);
                byte[] image = Read(file, FindResourceW(file, (IntPtr)id, (IntPtr)3));
                if (!group.Skip(dst).Take(12).SequenceEqual(ico.Skip(src).Take(12)) ||
                    image.Length != BitConverter.ToInt32(ico, src + 8) ||
                    offset < 6 + 16 * count || !image.SequenceEqual(ico.Skip(offset).Take(image.Length)))
                    throw new InvalidDataException("Mismatched " + size + "px icon in " + path);
            }
            return count;
        } finally { FreeLibrary(file); }
    }
}
'@
}

$exe = (Get-Item -LiteralPath $ExePath).FullName
$icon = [IO.File]::ReadAllBytes((Get-Item -LiteralPath $IconPath).FullName)
$count = [YqdeskIconResources]::Verify($exe, $icon)
Write-Host "Verified $count primary icon frames in $exe."
