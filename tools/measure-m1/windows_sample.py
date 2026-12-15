"""Read-only Windows probes. No WMI service launch or privileged operations."""

import ctypes as c
import time
from ctypes import wintypes as w
from uuid import UUID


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
            now = c.c_uint64()
            kernel.GetSystemTimePreciseAsFileTime(c.byref(now))
            return (now.value - created.value) / 10000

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
        return dict(sample_ms=after, private_bytes=counters.PrivateUsage)
    finally:
        kernel.CloseHandle(handle)
