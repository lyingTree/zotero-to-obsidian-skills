function Get-PublicPath([string]$Path) {
  if ($Path.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { return '\\' + $Path.Substring(8) }
  if ($Path.StartsWith('\\?\')) { return $Path.Substring(4) }
  return $Path
}
function Get-NativeIoPath([string]$Path) {
  if ($Path.StartsWith('\\?\')) { return $Path }
  $Path = $Path.Replace('/', '\')
  if ($Path.StartsWith('\\')) { return '\\?\UNC\' + $Path.Substring(2) }
  return '\\?\' + $Path
}
function ConvertTo-Z2oTimeout([string]$Value) {
  $seconds = 0
  if ($Value -notmatch '^[0-9]+\z' -or -not [int]::TryParse($Value, [ref]$seconds) -or $seconds -lt 1 -or $seconds -gt 2147483) {
    throw 'TimeoutSeconds must be an integer from 1 through 2147483.'
  }
  return $seconds
}
function Invoke-Z2oExecutable([string]$Executable, [string[]]$Arguments, [switch]$Quiet, [string]$StderrFile,
    [string]$Seconds = '120', [string]$InputText) {
  $milliseconds = (ConvertTo-Z2oTimeout $Seconds) * 1000
  $Executable = Get-PublicPath $Executable
  # Process.Start supplies a null lpApplicationName (MAX_PATH limit on argv[0]).
  if (-not ('Z2o.LongPathProcess' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

namespace Z2o {
  public static class LongPathProcess {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Startup {
      public int size;
      public string reserved, desktop, title;
      public int x, y, width, height, charsX, charsY, fill, flags;
      public short show, reservedLength;
      public IntPtr reservedBytes, stdin, stdout, stderr;
    }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct StartupEx { public Startup basic; public IntPtr attributes; }
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref UIntPtr bytes);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute,
      IntPtr value, UIntPtr size, IntPtr previous, IntPtr returned);
    [DllImport("kernel32.dll")]
    static extern void DeleteProcThreadAttributeList(IntPtr list);
    [StructLayout(LayoutKind.Sequential)]
    struct Child { public IntPtr process, thread; public int processId, threadId; }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool CreateProcessW(string app, StringBuilder command, IntPtr processSecurity,
      IntPtr threadSecurity, bool inherit, uint flags, IntPtr environment, string directory,
      ref StartupEx startup, out Child child);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern uint WaitForSingleObject(IntPtr handle, uint timeout);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetExitCodeProcess(IntPtr handle, out int code);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool TerminateProcess(IntPtr handle, uint code);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern IntPtr CreateJobObjectW(IntPtr security, IntPtr name);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool TerminateJobObject(IntPtr job, uint code);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern uint ResumeThread(IntPtr thread);

    static Child StartSuspended(string app, string arguments, string directory, Startup streams) {
      UIntPtr bytes = UIntPtr.Zero;
      if (InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref bytes) ||
          Marshal.GetLastWin32Error() != 122 || bytes == UIntPtr.Zero)
        throw new Win32Exception(Marshal.GetLastWin32Error());
      var startup = new StartupEx { basic = streams };
      startup.basic.size = Marshal.SizeOf(startup);
      startup.attributes = Marshal.AllocHGlobal(checked((IntPtr)(long)bytes.ToUInt64()));
      try {
        if (!InitializeProcThreadAttributeList(startup.attributes, 1, 0, ref bytes))
          throw new Win32Exception(Marshal.GetLastWin32Error());
        IntPtr handles = IntPtr.Zero;
        try {
          IntPtr[] standard = { streams.stdin, streams.stdout, streams.stderr };
          int length = standard.Length * IntPtr.Size;
          handles = Marshal.AllocHGlobal(length);
          Marshal.Copy(standard, 0, handles, standard.Length);
          if (!UpdateProcThreadAttribute(startup.attributes, 0, (IntPtr)0x20002, // HANDLE_LIST
              handles, (UIntPtr)length, IntPtr.Zero, IntPtr.Zero))
            throw new Win32Exception(Marshal.GetLastWin32Error());
          Child child;
          // CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED
          if (!CreateProcessW(app, new StringBuilder("z2o.exe " + arguments), IntPtr.Zero,
              IntPtr.Zero, true, 0x08080004, IntPtr.Zero, directory, ref startup, out child))
            throw new Win32Exception(Marshal.GetLastWin32Error());
          return child;
        } finally {
          DeleteProcThreadAttributeList(startup.attributes);
          Marshal.FreeHGlobal(handles);
        }
      } finally { Marshal.FreeHGlobal(startup.attributes); }
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Accounting {
      public long user, kernel, periodUser, periodKernel;
      public uint faults, total, active, terminated;
    }
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool QueryInformationJobObject(IntPtr job, int kind, out Accounting info,
        int size, IntPtr returned);
    static void WaitForCleanup(IntPtr child, IntPtr job) {
      var elapsed = System.Diagnostics.Stopwatch.StartNew();
      uint result = WaitForSingleObject(child, 5000);
      if (result == UInt32.MaxValue) throw new Win32Exception(Marshal.GetLastWin32Error());
      if (result != 0) throw new InvalidOperationException("后代清理未完成");
      while (job != IntPtr.Zero) {
        Accounting info;
        if (!QueryInformationJobObject(job, 1, out info, Marshal.SizeOf(typeof(Accounting)), IntPtr.Zero))
          throw new Win32Exception(Marshal.GetLastWin32Error());
        if (info.active == 0) return;
        if (elapsed.ElapsedMilliseconds >= 5000) throw new InvalidOperationException("后代清理未完成");
        System.Threading.Thread.Sleep(10);
      }
    }
    static FileStream TemporaryStream() {
      return new FileStream(Path.Combine(Path.GetTempPath(), Path.GetRandomFileName()),
          FileMode.CreateNew, FileAccess.ReadWrite, FileShare.Read | FileShare.Inheritable,
          4096, FileOptions.DeleteOnClose);
    }
    static string ReadOutput(FileStream stream) {
      stream.Position = 0;
      using (var reader = new StreamReader(stream, Encoding.UTF8)) return reader.ReadToEnd();
    }
    public static string Run(string app, string arguments, string directory, int timeout,
        string stderrFile, string inputText, out string diagnostics, out int code) {
      diagnostics = "";
      using (var errors = String.IsNullOrEmpty(stderrFile) ? TemporaryStream() : new FileStream(stderrFile,
          FileMode.Create, FileAccess.Write, FileShare.Read | FileShare.Inheritable))
      using (var input = TemporaryStream())
      using (var output = TemporaryStream()) {
        if (!String.IsNullOrEmpty(inputText)) {
          byte[] bytes = Encoding.UTF8.GetBytes(inputText);
          input.Write(bytes, 0, bytes.Length);
          input.Position = 0;
        }
        var startup = new Startup();
        startup.flags = 0x100; // STARTF_USESTDHANDLES
        startup.stdout = output.SafeFileHandle.DangerousGetHandle();
        startup.stdin = input.SafeFileHandle.DangerousGetHandle();
        startup.stderr = errors.SafeFileHandle.DangerousGetHandle();
        Child child = StartSuspended(app, arguments, directory, startup);
        IntPtr job = IntPtr.Zero;
        try {
          // Assign before the main thread can spawn a child. Normal completion leaves descendants running.
          job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
          if (job == IntPtr.Zero || !AssignProcessToJobObject(job, child.process) ||
              ResumeThread(child.thread) == UInt32.MaxValue) {
            int error = Marshal.GetLastWin32Error();
            if (!TerminateProcess(child.process, 1)) throw new Win32Exception(Marshal.GetLastWin32Error());
            WaitForCleanup(child.process, IntPtr.Zero);
            throw new Win32Exception(error);
          }
          uint result = WaitForSingleObject(child.process, (uint)timeout);
          if (result == 258) {
            if (!TerminateJobObject(job, 1)) throw new Win32Exception(Marshal.GetLastWin32Error());
            WaitForCleanup(child.process, job);
            throw new TimeoutException("运行器执行超时，已终止子进程。");
          }
          if (result != 0 || !GetExitCodeProcess(child.process, out code))
            throw new Win32Exception(Marshal.GetLastWin32Error());
          if (String.IsNullOrEmpty(stderrFile)) diagnostics = ReadOutput(errors);
          return ReadOutput(output);
        } finally { if (job != IntPtr.Zero) CloseHandle(job); CloseHandle(child.thread); CloseHandle(child.process); }
      }
    }
  }
}
'@
  }
  $app = Get-NativeIoPath $Executable
  $command = ($Arguments | ForEach-Object {
    '"' + (($_ -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
  }) -join ' '
  $code = 0
  $directory = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
  $diagnostics = ''
  $output = [Z2o.LongPathProcess]::Run($app, $command, $directory, $milliseconds, $StderrFile, $InputText, [ref]$diagnostics, [ref]$code)
  if ($diagnostics -and -not $Quiet) {
    Write-Z2oDiagnostic $diagnostics -ErrorAction Continue
  }
  if ($output) { $output }
  $global:LASTEXITCODE = $code
}
function Write-Z2oDiagnostic {
  [CmdletBinding()]param([string]$Text)
  # Out-File supplies the final line ending when formatting an error record.
  $message = $Text -creplace '(?:\r\n|\n)\z', ''
  $record = [Management.Automation.ErrorRecord]::new([Exception]::new($message), 'Z2oStderr',
    [Management.Automation.ErrorCategory]::NotSpecified, $null)
  # Keep the ErrorRecord for stream 2 and $Error. Its scalar formatting view
  # prevents Windows PowerShell's error formatter from prefixing or wrapping JSON.
  $record.PSObject.TypeNames.Clear()
  $record.PSObject.TypeNames.Add('System.String')
  $PSCmdlet.WriteError($record)
}
