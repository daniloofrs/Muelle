# Symbolizes the latest Muelle crash dump using dbghelp.dll and muelle.pdb.
# Usage: scripts/Analyze-CrashDump.ps1 [-DumpPath <path>] [-SymbolDir <path>]
param(
    [string]$DumpPath = '',
    [string]$SymbolDir = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $DumpPath) {
    $dump = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'CrashDumps') -Filter 'muelle.exe.*.dmp' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $dump) {
        throw "No muelle.exe.*.dmp found in $env:LOCALAPPDATA\CrashDumps"
    }
    $DumpPath = $dump.FullName
}

if (-not $SymbolDir) {
    $SymbolDir = Join-Path $root 'target\release'
}

if (-not (Test-Path $DumpPath)) {
    throw "Dump not found: $DumpPath"
}

$py = @'
import ctypes, os, struct, sys

dmp_path, sym_dir = sys.argv[1], sys.argv[2]
data = open(dmp_path, 'rb').read()
sig, ver, nstreams, dir_rva = struct.unpack_from('<4sIII', data, 0)
if sig != b'MDMP':
    raise RuntimeError(f'Not a minidump: {sig!r}')

streams = {}
for i in range(nstreams):
    stype, dsize, rva = struct.unpack_from('<III', data, dir_rva + i * 12)
    streams[stype] = (rva, dsize)

if 6 not in streams:
    raise RuntimeError('ExceptionStream missing from minidump')

rva, _ = streams[6]
tid, _, exc_code, _, _, exc_addr, _ = struct.unpack_from('<IIIIQQI', data, rva)
print(f'Dump: {dmp_path}')
print(f'Crash TID={tid} Code=0x{exc_code:08X} Addr=0x{exc_addr:016X}')

mods = []
if 4 in streams:
    rva, _ = streams[4]
    nmods, = struct.unpack_from('<I', data, rva)
    for i in range(nmods):
        off = rva + 4 + i * 108
        base, size, _, _, name_rva = struct.unpack_from('<QIIII', data, off)
        nlen, = struct.unpack_from('<I', data, name_rva)
        name = data[name_rva+4:name_rva+4+nlen].decode('utf-16le', errors='replace')
        mods.append((base, size, os.path.basename(name)))

muelle = next((m for m in mods if m[2].lower() == 'muelle.exe'), None)
if not muelle:
    raise RuntimeError('muelle.exe module not found in minidump')

muelle_base, muelle_size, _ = muelle
hits = []
if 3 in streams:
    rva, _ = streams[3]
    nthreads, = struct.unpack_from('<I', data, rva)
    for i in range(nthreads):
        off = rva + 4 + i * 48
        t_id, _, _, _, _, _, stack_size, stack_rva, _, _ = struct.unpack_from('<IIIIQQIIII', data, off)
        if t_id == tid:
            stack_bytes = data[stack_rva:stack_rva+stack_size]
            for pos in range(0, len(stack_bytes) - 8, 8):
                val, = struct.unpack_from('<Q', stack_bytes, pos)
                if muelle_base <= val < muelle_base + muelle_size:
                    hits.append((pos, val))
            break

print(f'muelle.exe return addresses on crash stack: {len(hits)}')
if not hits:
    sys.exit(0)

dbghelp = ctypes.WinDLL('dbghelp.dll')
hproc = ctypes.c_void_p(0x1234)
dbghelp.SymSetOptions(0x12)
if not dbghelp.SymInitialize(hproc, sym_dir.encode('utf-8'), False):
    raise RuntimeError(f'SymInitialize failed: {ctypes.GetLastError()}')

exe_path = os.path.join(sym_dir, 'muelle.exe').encode('utf-8')
dbghelp.SymLoadModuleEx.restype = ctypes.c_uint64
mod = dbghelp.SymLoadModuleEx(hproc, None, exe_path, None, ctypes.c_uint64(muelle_base), muelle_size, None, 0)
if not mod:
    raise RuntimeError(f'SymLoadModuleEx failed: {ctypes.GetLastError()}')

class SYMBOL_INFO(ctypes.Structure):
    _fields_ = [
        ('SizeOfStruct', ctypes.c_uint32),
        ('TypeIndex', ctypes.c_uint32),
        ('Reserved', ctypes.c_uint64 * 2),
        ('Index', ctypes.c_uint32),
        ('Size', ctypes.c_uint32),
        ('ModBase', ctypes.c_uint64),
        ('Flags', ctypes.c_uint32),
        ('Value', ctypes.c_uint64),
        ('Address', ctypes.c_uint64),
        ('Register', ctypes.c_uint32),
        ('Scope', ctypes.c_uint32),
        ('Tag', ctypes.c_uint32),
        ('NameLen', ctypes.c_uint32),
        ('MaxNameLen', ctypes.c_uint32),
        ('Name', ctypes.c_char * 1024),
    ]

class IMAGEHLP_LINE64(ctypes.Structure):
    _fields_ = [
        ('SizeOfStruct', ctypes.c_uint32),
        ('Key', ctypes.c_void_p),
        ('LineNumber', ctypes.c_uint32),
        ('FileName', ctypes.c_char_p),
        ('Address', ctypes.c_uint64),
    ]

for pos, addr in hits:
    sym = SYMBOL_INFO()
    sym.SizeOfStruct = 88
    sym.MaxNameLen = 1024
    disp = ctypes.c_uint64(0)
    sym_name = '<unknown>'
    if dbghelp.SymFromAddr(hproc, ctypes.c_uint64(addr), ctypes.byref(disp), ctypes.byref(sym)):
        sym_name = f"{sym.Name.decode('utf-8', 'replace')} + 0x{disp.value:X}"
    line = IMAGEHLP_LINE64()
    line.SizeOfStruct = ctypes.sizeof(IMAGEHLP_LINE64)
    ldisp = ctypes.c_uint32(0)
    loc = ''
    if dbghelp.SymGetLineFromAddr64(hproc, ctypes.c_uint64(addr), ctypes.byref(ldisp), ctypes.byref(line)):
        loc = f" ({line.FileName.decode('utf-8', 'replace')}:{line.LineNumber})"
    print(f'  +0x{pos:04X}: muelle+0x{addr - muelle_base:X} {sym_name}{loc}')
'@

$py | python - $DumpPath $SymbolDir
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
