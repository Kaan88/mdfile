using System;
using System.Collections;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

// Start the viewer in a private job before any viewer code can create an engine process.
public sealed class S8MdviewJob : IDisposable {
    private const uint KillOnClose = 0x2000;
    private const uint CreateFlags = 0x08080404; // No console, extended startup, Unicode environment, suspended.
    private static readonly IntPtr HandleList = new IntPtr(0x00020002);
    private static readonly IntPtr JobList = new IntPtr(0x0002000D);
    private readonly SafeFileHandle job;

    public S8MdviewJob() {
        job = CreateJobObjectW(IntPtr.Zero, null);
        if (job.IsInvalid) throw Error("CreateJobObject");
        var limits = new ExtendedLimits();
        limits.Basic.Flags = KillOnClose;
        if (!SetInformationJobObject(job, 9, ref limits, Marshal.SizeOf(typeof(ExtendedLimits)))) {
            var error = Error("Set job kill-on-close");
            job.Dispose();
            throw error;
        }
    }

    public uint ActiveProcesses {
        get {
            Accounting info;
            if (!QueryInformationJobObject(job, 1, out info, Marshal.SizeOf(typeof(Accounting)), IntPtr.Zero))
                throw Error("Query job processes");
            return info.Active;
        }
    }

    public void Terminate() {
        if (!TerminateJobObject(job, 1)) throw Error("Terminate job");
    }

    public void Dispose() {
        job.Dispose();
    }

    public Process Start(ProcessStartInfo start, string logPath) {
        var security = new Security { Size = Marshal.SizeOf(typeof(Security)), Inherit = true };
        using (var log = CreateFileW(logPath, 0x40000000, 1, ref security, 1, 0x80, IntPtr.Zero))
        using (var nul = CreateFileW("NUL", 0xC0000000, 3, ref security, 3, 0x80, IntPtr.Zero)) {
            if (log.IsInvalid || nul.IsInvalid) throw Error("Open child standard handles");
            return Start(start, log.DangerousGetHandle(), nul.DangerousGetHandle());
        }
    }

    private Process Start(ProcessStartInfo start, IntPtr log, IntPtr nul) {
        var environment = new List<string>();
        foreach (DictionaryEntry entry in start.EnvironmentVariables)
            environment.Add(entry.Key + "=" + entry.Value);
        environment.Sort(StringComparer.OrdinalIgnoreCase);

        int ptr = IntPtr.Size;
        IntPtr bytes = IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero, 2, 0, ref bytes); // Returns its required size.
        if (bytes == IntPtr.Zero) throw Error("Size process attributes");
        IntPtr attributes = IntPtr.Zero, handles = IntPtr.Zero, jobs = IntPtr.Zero, env = IntPtr.Zero;
        bool initialized = false;
        try {
            attributes = Marshal.AllocHGlobal(bytes);
            if (!InitializeProcThreadAttributeList(attributes, 2, 0, ref bytes))
                throw Error("Initialize process attributes");
            initialized = true;
            handles = Marshal.AllocHGlobal(2 * ptr);
            jobs = Marshal.AllocHGlobal(ptr);
            env = Marshal.StringToHGlobalUni(String.Join("\0", environment) + "\0");
            Marshal.Copy(new[] { log, nul }, 0, handles, 2);
            Marshal.WriteIntPtr(jobs, job.DangerousGetHandle());
            if (!UpdateProcThreadAttribute(attributes, 0, HandleList, handles, new IntPtr(2 * ptr), IntPtr.Zero, IntPtr.Zero) ||
                !UpdateProcThreadAttribute(attributes, 0, JobList, jobs, new IntPtr(ptr), IntPtr.Zero, IntPtr.Zero))
                throw Error("Set process handle and job lists");

            var startup = new StartupEx();
            startup.Info.Size = Marshal.SizeOf(typeof(StartupEx));
            startup.Info.Flags = 0x100; // STARTF_USESTDHANDLES
            startup.Info.StdInput = nul;
            startup.Info.StdOutput = nul;
            startup.Info.StdError = log;
            startup.Attributes = attributes;
            var command = new StringBuilder("\"" + start.FileName + "\" " + start.Arguments);
            ProcessInfo child;
            if (!CreateProcessW(start.FileName, command, IntPtr.Zero, IntPtr.Zero, true, CreateFlags,
                    env, start.WorkingDirectory, ref startup, out child))
                throw Error("Create viewer in job");
            using (var processHandle = new SafeFileHandle(child.Process, true))
            using (var threadHandle = new SafeFileHandle(child.Thread, true)) {
                var process = Process.GetProcessById(child.Pid);
                try {
                    // Hold a process handle before the thread runs, even if the viewer exits quickly.
                    if (process.Handle == IntPtr.Zero || ResumeThread(threadHandle) == UInt32.MaxValue)
                        throw Error("Resume viewer");
                    return process;
                } catch {
                    process.Dispose();
                    throw;
                }
            }
        } finally {
            if (initialized) DeleteProcThreadAttributeList(attributes);
            Marshal.FreeHGlobal(attributes);
            Marshal.FreeHGlobal(handles);
            Marshal.FreeHGlobal(jobs);
            Marshal.FreeHGlobal(env);
        }
    }

    private static Win32Exception Error(string operation) {
        int code = Marshal.GetLastWin32Error();
        return new Win32Exception(code, operation + ": " + new Win32Exception(code).Message);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BaseLimits {
        public long PerProcessTime, PerJobTime;
        public uint Flags;
        public UIntPtr MinWorkingSet, MaxWorkingSet;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ExtendedLimits {
        public BaseLimits Basic;
        public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Accounting {
        public long UserTime, KernelTime, PeriodUserTime, PeriodKernelTime;
        public uint PageFaults, Total, Active, Terminated;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Security {
        public int Size;
        public IntPtr Descriptor;
        [MarshalAs(UnmanagedType.Bool)] public bool Inherit;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Startup {
        public int Size;
        public IntPtr Reserved, Desktop, Title;
        public int X, Y, Width, Height, XChars, YChars, Fill, Flags;
        public short ShowWindow, Reserved2Size;
        public IntPtr Reserved2, StdInput, StdOutput, StdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupEx {
        public Startup Info;
        public IntPtr Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo {
        public IntPtr Process, Thread;
        public int Pid, Tid;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateJobObjectW(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(SafeFileHandle job, int kind, ref ExtendedLimits info, int size);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, out Accounting info, int size, IntPtr returned);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateJobObject(SafeFileHandle job, uint exitCode);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, uint share, ref Security security, int disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(IntPtr list, int flags, IntPtr attribute, IntPtr value, IntPtr size, IntPtr old, IntPtr returned);
    [DllImport("kernel32.dll")]
    private static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcessW(string application, StringBuilder command, IntPtr processSecurity, IntPtr threadSecurity, bool inherit,
        uint flags, IntPtr environment, string directory, ref StartupEx startup, out ProcessInfo process);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint ResumeThread(SafeFileHandle thread);
}
