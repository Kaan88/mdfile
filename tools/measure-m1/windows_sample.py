"""Windows probes, campaign lock and executable pin."""

import ctypes as c
from contextlib import contextmanager
import os
import re
import stat
import time
from ctypes import wintypes as w
from uuid import UUID


def fixed_device(path):
    kernel = c.WinDLL("kernel32", use_last_error=True)
    device = c.create_unicode_buffer(1024)
    if (not kernel.QueryDosDeviceW(path.drive, device, len(device))
            or not re.fullmatch(r"\\Device\\HarddiskVolume\d+", device.value, re.I)
            or kernel.GetDriveTypeW(path.anchor) != 3):
        raise ValueError(f"expected direct fixed disk: {path.drive}")
    return device.value.lower()


def check_local(path, *, allow_root=False):
    """Reject aliases before traversing components (including directory junctions)."""
    if (not path.is_absolute() or not re.fullmatch(r"[A-Za-z]:", path.drive)
            or (not allow_root and not path.name)
            or any(part.endswith((" ", ".")) or ":" in part for part in path.parts[1:])):
        raise ValueError(f"expected absolute non-root local path: {path}")
    device = fixed_device(path)
    for part in [*reversed(path.parents), path]:
        if part.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError(f"reparse point: {part}")
    if path.resolve(strict=True) != path:
        raise ValueError(f"noncanonical path: {path}")
    return device


@contextmanager
def held_file(path, *, lock=False):
    """OPEN_ALWAYS with no sharing for lock; OPEN_EXISTING, share-read only for image."""
    import msvcrt

    kernel = c.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.restype = w.HANDLE
    create.argtypes = (w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID, w.DWORD, w.DWORD, w.HANDLE)
    handle = create(str(path), 0x80000000, 0 if lock else 1, None,
                    4 if lock else 3, 0x00200000, None)  # OPEN_REPARSE_POINT
    if handle == w.HANDLE(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY | os.O_NOINHERIT)
    except BaseException:
        kernel.CloseHandle(w.HANDLE(handle))
        raise
    with os.fdopen(fd, "rb") as stream:
        if os.fstat(fd).st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError(f"reparse point: {path}")
        yield stream


class Counters(c.Structure):
    # PROCESS_MEMORY_COUNTERS_EX
    _fields_ = [("cb", w.DWORD), ("PageFaultCount", w.DWORD)] + [
        (name, c.c_size_t) for name in (
            "PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage",
            "QuotaPagedPoolUsage", "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage",
            "PagefileUsage", "PeakPagefileUsage", "PrivateUsage",
        )
    ]


def boot_id():
    # SYSTEM_BOOT_ENVIRONMENT_INFORMATION starts with BootIdentifier (GUID).
    info = c.create_string_buffer(64)
    query = c.WinDLL("ntdll").NtQuerySystemInformation
    query.restype = w.LONG
    size = w.ULONG()
    status = query(90, c.byref(info), c.sizeof(info), c.byref(size))
    if status != 0 or size.value < 16:
        raise OSError(f"cannot identify this boot: NTSTATUS {status:#x}")
    guid = UUID(bytes_le=info.raw[:16])
    if guid.int == 0:
        raise OSError("empty boot GUID")
    return str(guid)


def filetime(kernel=None):
    """Precise UTC FILETIME, in the same 100 ns units as GetProcessTimes."""
    kernel = kernel or c.WinDLL("kernel32")
    now = c.c_uint64()
    kernel.GetSystemTimePreciseAsFileTime(c.byref(now))
    return now.value


def sample(process):
    kernel = c.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    # PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    handle = w.HANDLE(kernel.OpenProcess(0x410, False, process.pid))
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        created, exited, system, user = (c.c_uint64() for _ in range(4))
        if not kernel.GetProcessTimes(handle, c.byref(created), c.byref(exited),
                                      c.byref(system), c.byref(user)):
            raise c.WinError(c.get_last_error())

        def age_ms():
            return (filetime(kernel) - created.value) / 10000

        remaining = 3000 - age_ms()
        if remaining > 3100:
            raise RuntimeError("creation clock mismatch")
        if remaining > 0:
            time.sleep(remaining / 1000)
            if process.poll() is not None:
                raise RuntimeError("exited before memory sample")
        counters = Counters()
        counters.cb = c.sizeof(counters)
        before = age_ms()
        if not kernel.K32GetProcessMemoryInfo(handle, c.byref(counters), counters.cb):
            raise c.WinError(c.get_last_error())
        after = age_ms()
        if process.poll() is not None or not 3000 <= before <= after <= 3100:
            raise RuntimeError(f"invalid memory sample window {before}..{after} ms")
        return dict(created_ft=created.value, sample_ms=after, private_bytes=counters.PrivateUsage)
    finally:
        kernel.CloseHandle(handle)
