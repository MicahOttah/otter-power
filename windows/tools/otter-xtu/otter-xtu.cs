// otter-xtu.exe - thin bridge to Intel XTU's in-process DirectConnect server.
//
// XTU's managed client API lives in assemblies that are only shipped with the
// XTU install, so this helper is compiled against them by path at build time
// and loads them at run time from wherever XTU happens to be installed.
//
// The helper is a long-lived process: the privileged service writes one plain
// text command per line on stdin and reads one JSON object per line back.
//
//   read            -> { "ok":true, "controls":[...], "monitors":[...] }
//   set <id> <val>  -> { "ok":true, "requiresReboot":false }
//   quit            -> exits
//
// Must run elevated: DirectConnect talks to the XTU IOC driver directly.

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Text;

internal static class Program
{
    private static readonly List<string> ProbeDirs = new List<string>();
    private static object _library;
    private static object _tuning;
    private static object _monitoring;
    private static Type _tuningIf;
    private static Type _monitoringIf;
    private static object _msrAccess;
    private static string _msrError;
    /// How many times the thermal register has been read since the driver was
    /// opened. The first two are thrown away.
    private static int _thermalReads;
    private static string _monitorStartError;
    private static string _traceFile;
    private static int _controlWaits;

    /// XTU's list of controls, waiting for it to finish building it.
    ///
    /// XTU builds that list while it is still starting up, and a client that
    /// asks too early is told that there are no controls at all - and is never
    /// told otherwise. That is what happens when this helper connects in the
    /// same moment the XTU service is starting, which is what happens on every
    /// boot: the service starts, the helper starts, and they race.
    ///
    /// The answer is asked for again a few times, and XTU is asked to look
    /// again in between. The list is returned empty if it never turns up.
    private static System.Collections.IEnumerable GetControls(int attempts)
    {
        MethodInfo getControls = _tuningIf.GetMethod("GetAvailableControls", Type.EmptyTypes);
        MethodInfo rescan = _tuningIf.GetMethod("RescanAvailableControls", Type.EmptyTypes);
        System.Collections.IEnumerable controls = null;
        bool threw = false;
        for (int attempt = 0; attempt < attempts; attempt++)
        {
            try
            {
                controls = getControls.Invoke(_tuning, null) as System.Collections.IEnumerable;
                threw = false;
            }
            catch { threw = true; }
            if (!threw && controls != null && controls.GetEnumerator().MoveNext())
            {
                _controlCount = CountOf(controls);
                return controls;
            }
            if (attempt + 1 < attempts)
            {
                try { if (rescan != null) rescan.Invoke(_tuning, null); } catch { }
                System.Threading.Thread.Sleep(750);
            }
        }
        if (!threw) _controlCount = 0;
        return threw ? null : controls;
    }

    /// How many items a list holds.
    private static int CountOf(System.Collections.IEnumerable items)
    {
        if (items == null) return 0;
        var collection = items as System.Collections.ICollection;
        if (collection != null) return collection.Count;
        int count = 0;
        var e = items.GetEnumerator();
        while (e.MoveNext()) count++;
        return count;
    }

    /// Write a line to the trace file, when one was asked for.
    ///
    /// The trace is the only way to tell where a stuck call is, because the
    /// helper can be waiting inside XTU with nothing to show for it.
    private static void Trace(string message)
    {
        if (_traceFile == null) return;
        try
        {
            using (StreamWriter w = new StreamWriter(_traceFile, true))
            {
                w.WriteLine(DateTime.Now.ToString("HH:mm:ss.fff") + " " + message);
            }
        }
        catch { }
    }
    private static int _hardwareCount = -1;
    private static int _systemInfoCount = -1;
    private static string _mode = "direct";
    private static int _controlCount = -1;

    private static int Main(string[] args)
    {
        try
        {
            // The output has to be UTF-8. The console code page on this machine is
            // IBM437, and XTU's own strings carry a degree sign in the unit of a
            // temperature. Written in the console code page that is a lone 0xF8
            // byte, which is not valid UTF-8 and makes the reader on the other
            // side throw the whole answer away.
            try { Console.OutputEncoding = new UTF8Encoding(false); }
            catch { }

            if (!LocateXtu(out string root))
            {
                Fail("Intel XTU is not installed (looked in Program Files for 'Extreme Tuning Utility').");
                return 3;
            }

            ProbeDirs.Add(Path.Combine(root, "Client"));
            ProbeDirs.Add(Path.Combine(root, "Drivers"));
            ProbeDirs.Add(Path.Combine(root, "Binaries"));
            AppDomain.CurrentDomain.AssemblyResolve += ResolveAssembly;
            AppDomain.CurrentDomain.UnhandledException += (s, e) =>
                WriteLine("{\"ok\":false,\"error\":\"unhandled: " + Escape(e.ExceptionObject.ToString()) + "\"}");

            // DirectConnect talks to the XTU driver itself and so needs
            // Administrator rights. The service mode goes through XtuService
            // instead, which runs as SYSTEM, so it works from an elevated
            // helper without the caller being elevated itself.
            string mode = Environment.GetEnvironmentVariable("OTTER_XTU_MODE");
            if (string.IsNullOrEmpty(mode)) mode = "direct";
            if (mode != "direct" && mode != "service") mode = "direct";

            _traceFile = Environment.GetEnvironmentVariable("OTTER_XTU_TRACE");
            Trace("starting, mode=" + mode + ", pid=" + Process.GetCurrentProcess().Id);

            bool connected = Connect(mode == "direct");
            _mode = mode;
            Trace("connected=" + connected);
            if (!connected && mode == "direct")
            {
                Fail("Could not connect to the XTU core server. DirectConnect needs Administrator rights.");
                return 4;
            }
            if (!connected)
            {
                Fail("Could not connect to the XTU core server in service mode.");
                return 4;
            }

            // DirectConnect talks to the XTU driver itself. Sometimes the
            // driver hands back no controls - usually because another XTU
            // session is holding the tuning mutex - and then the only way
            // forward is the XTU service, which runs as SYSTEM. Try that
            // before giving up.
            Trace("checking the control list");
            BuildSnapshot();
            Trace("control count=" + _controlCount);
            if (_controlCount <= 0 && _mode == "direct")
            {
                Trace("no controls, trying the XTU service instead");
                CloseLibrary();
                if (Connect(false))
                {
                    _mode = "service";
                    Trace("connected through the XTU service");
                }
            }

            if (args.Length > 0 && args[0] == "--once")
            {
                WriteLine(BuildSnapshot());
                return 0;
            }

            string line;
            while ((line = Console.In.ReadLine()) != null)
            {
                line = line.Trim();
                if (line.Length == 0) continue;
                if (line == "quit" || line == "exit") return 0;
                string[] parts = line.Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
                if (parts[0] == "read")
                {
                    Trace("read");
                    WriteLine(BuildSnapshot());
                    Trace("read done");
                }
                else if (parts[0] == "quick")
                {
                    Trace("quick");
                    WriteLine(BuildQuickSnapshot());
                    Trace("quick done");
                }
                else if (parts[0] == "set" && parts.Length >= 3)
                {
                    WriteLine(ApplyControl(parts[1], parts[2]));
                }
                else if (parts[0] == "msr" && parts.Length >= 2)
                {
                    WriteLine(ReadMsr(parts[1]));
                }
                else if (parts[0] == "msrs")
                {
                    WriteLine(ReadMsrSet());
                }
                else if (parts[0] == "probe")
                {
                    WriteLine(Probe());
                }
                else if (parts[0] == "sig")
                {
                    WriteLine(Signatures());
                }
                else if (parts[0] == "sysinfo")
                {
                    WriteLine(SystemInfo());
                }
                else if (parts[0] == "mon")
                {
                    WriteLine(MonitorDetail());
                }
                else if (parts[0] == "types")
                {
                    WriteLine(ListTypes(parts.Length > 1 ? parts[1] : ""));
                }
                else if (parts[0] == "dll" && parts.Length >= 2)
                {
                    WriteLine(DumpType(parts[1]));
                }
                else if (parts[0] == "msrfield" && parts.Length >= 2)
                {
                    WriteLine(ReadMsrField(parts[1]));
                }
                else if (parts[0] == "cpuinfo" && parts.Length >= 3)
                {
                    WriteLine(CpuInfo(parts[1], parts[2]));
                }
                else if (parts[0] == "cpuinfoscan")
                {
                    WriteLine(CpuInfoScan());
                }
                else if (parts[0] == "msrdelta" && parts.Length >= 3)
                {
                    WriteLine(MsrDelta(parts[1], parts[2]));
                }
                else
                {
                    WriteLine("{\"ok\":false,\"error\":\"unknown command\"}");
                }
                Console.Out.Flush();
            }
            return 0;
        }
        catch (Exception ex)
        {
            Fail(ex.ToString());
            return 2;
        }
    }

    // ---------------------------------------------------------------- output

    private static void WriteLine(string json)
    {
        // Every answer is checked before it goes out. A malformed answer would
        // otherwise be read as a broken connection on the other side, which
        // hides the real cause.
        if (!IsWellFormedJson(json))
        {
            json = "{\"ok\":false,\"error\":\"the helper built a malformed answer\"}";
        }
        Console.Out.WriteLine(json);
        Console.Out.Flush();
    }

    private static void Fail(string message)
    {
        WriteLine("{\"ok\":false,\"error\":\"" + Escape(message) + "\"}");
    }

    private static string Escape(string s)
    {
        if (s == null) return "";
        StringBuilder sb = new StringBuilder(s.Length + 16);
        foreach (char c in s)
        {
            switch (c)
            {
                case '"': sb.Append("\\\""); break;
                case '\\': sb.Append("\\\\"); break;
                case '\n': sb.Append("\\n"); break;
                case '\r': sb.Append("\\r"); break;
                case '\t': sb.Append("\\t"); break;
                default:
                    if (c < 0x20) sb.Append("\\u").Append(((int)c).ToString("x4"));
                    else sb.Append(c);
                    break;
            }
        }
        return sb.ToString();
    }

    private static string Num(decimal d)
    {
        return d.ToString(CultureInfo.InvariantCulture);
    }

    // -------------------------------------------------------------- discovery

    private static bool LocateXtu(out string root)
    {
        root = null;

        string forced = Environment.GetEnvironmentVariable("OTTER_XTU_DIR");
        if (!string.IsNullOrEmpty(forced) && Directory.Exists(forced))
        {
            root = forced;
            return true;
        }

        var candidates = new List<string>();
        foreach (string env in new[] { "ProgramFiles", "ProgramW6432", "ProgramFiles(x86)" })
        {
            string pf = Environment.GetEnvironmentVariable(env);
            if (string.IsNullOrEmpty(pf)) continue;
            candidates.Add(Path.Combine(pf, "Intel", "Intel(R) Extreme Tuning Utility"));
            candidates.Add(Path.Combine(pf, "Intel", "Extreme Tuning Utility"));
        }
        foreach (string c in candidates)
        {
            if (Directory.Exists(c) && Directory.Exists(Path.Combine(c, "Client")))
            {
                root = c;
                return true;
            }
        }

        // Last resort: scan Program Files for the install folder.
        foreach (string env in new[] { "ProgramFiles", "ProgramW6432" })
        {
            string pf = Environment.GetEnvironmentVariable(env);
            if (string.IsNullOrEmpty(pf) || !Directory.Exists(pf)) continue;
            try
            {
                foreach (string d in Directory.GetDirectories(pf))
                {
                    string intel = Path.Combine(d, "Intel");
                    if (!Directory.Exists(intel)) continue;
                    foreach (string sub in Directory.GetDirectories(intel))
                    {
                        if (sub.IndexOf("Extreme Tuning Utility", StringComparison.OrdinalIgnoreCase) >= 0
                            && Directory.Exists(Path.Combine(sub, "Client")))
                        {
                            root = sub;
                            return true;
                        }
                    }
                }
            }
            catch { }
        }
        return false;
    }

    private static Assembly ResolveAssembly(object sender, ResolveEventArgs args)
    {
        string simple;
        try { simple = new AssemblyName(args.Name).Name; }
        catch { return null; }
        foreach (string dir in ProbeDirs)
        {
            string p = Path.Combine(dir, simple + ".dll");
            if (File.Exists(p))
            {
                try { return Assembly.LoadFrom(p); }
                catch { }
            }
        }
        return null;
    }

    // --------------------------------------------------------------- connect

    private static bool Connect(bool directConnect)
    {
        // Preload everything XTU ships so that the runtime resolver has a
        // chance to satisfy the cross references before we touch any type.
        string[] wanted = {
            "XtuCommon.dll", "IntelOverclockingSDK.dll", "XtuCoreClient.dll",
            "XtuCoreServer.dll", "HardwareAccess.dll", "HardwareAccessInterfaces.dll",
            "HardwareServices.dll", "HardwareServiceInterfaces.dll",
            "XtuApplication.dll", "XtuApplicationInterfaces.dll", "XtuInterface.dll"
        };
        Assembly core = null;
        foreach (string dir in ProbeDirs)
        {
            foreach (string n in wanted)
            {
                string p = Path.Combine(dir, n);
                if (!File.Exists(p)) continue;
                try { Assembly a = Assembly.LoadFrom(p); if (n == "XtuCoreClient.dll" && core == null) core = a; }
                catch { }
            }
        }
        if (core == null) return false;

        _controlCount = -1;

        Type libType = core.GetType("IronCity.Core.Client.ClientLibrary", true);
        _library = Activator.CreateInstance(libType);
        MethodInfo init = libType.GetMethod("Initialize", new[] { typeof(bool), typeof(string) });
        Trace("connect: initializing the core library");
        init.Invoke(_library, new object[] { directConnect, null });
        Trace("connect: the core library is up");

        _tuning = libType.GetProperty("Tuning").GetValue(_library, null);
        _monitoring = libType.GetProperty("Monitoring").GetValue(_library, null);

        // The SDK hides most of its surface behind interfaces, so look the
        // methods up on the interface rather than on the implementation type.
        _tuningIf = FindType("Intel.Overclocking.SDK.Tuning.ITuningLibrary");
        _monitoringIf = FindType("Intel.Overclocking.SDK.Monitoring.IMonitoringLibrary");
        if (_tuningIf == null || _monitoringIf == null)
        {
            return false;
        }

        InvokeNoArgs(_tuningIf, _tuning, "Initialize");
        Trace("connect: tuning is up");
        InvokeNoArgs(_monitoringIf, _monitoring, "Initialize");
        Trace("connect: monitoring is up");

        // The monitors only produce numbers once the polling loop is running.
        // It is started once, here, and left running: starting and stopping it
        // around every reading makes XTU's monitoring thread fight back.
        try
        {
            InvokeNoArgs(_monitoringIf, _monitoring, "Start");
            Trace("monitoring started");
        }
        catch (Exception ex)
        {
            _monitorStartError = ex.InnerException != null ? ex.InnerException.Message : ex.Message;
            Trace("monitoring did not start: " + _monitorStartError);
        }

        // The control and monitor lists are built from the hardware XTU finds.
        // Ask for it first, the way the XTU window does.
        try
        {
            MethodInfo getHardware = libType.GetMethod("GetHardware", Type.EmptyTypes);
            if (getHardware != null)
            {
                Trace("connect: asking for the hardware");
                var hardware = getHardware.Invoke(_library, null) as System.Collections.ICollection;
                _hardwareCount = hardware != null ? hardware.Count : -1;
            }
            MethodInfo getInfo = libType.GetMethod("GetAvailableSystemInfo", Type.EmptyTypes);
            if (getInfo != null)
            {
                Trace("connect: asking for the system information");
                var info = getInfo.Invoke(_library, null) as System.Collections.ICollection;
                _systemInfoCount = info != null ? info.Count : -1;
            }
        }
        catch { }
        return true;
    }

    private static void InvokeNoArgs(Type iface, object target, string method)
    {
        MethodInfo m = iface.GetMethod(method, Type.EmptyTypes);
        if (m != null) m.Invoke(target, null);
    }

    /// Let go of the XTU client so that a different connection can be made.
    private static void CloseLibrary()
    {
        try
        {
            if (_library != null)
            {
                MethodInfo close = _library.GetType().GetMethod("Close", Type.EmptyTypes);
                if (close != null) close.Invoke(_library, null);
            }
        }
        catch { }
        _library = null;
        _tuning = null;
        _monitoring = null;
    }

    // -------------------------------------------------------------- snapshot

    private static string BuildSnapshot()
    {
        string stage = "start";
        var sb = new StringBuilder(1 << 14);
        sb.Append("{\"ok\":true,\"controls\":[");
        try
        {
            stage = "get available controls";
            var controls = GetControls(6);
            stage = "enumerate controls";
            if (controls == null)
            {
                return "{\"ok\":false,\"error\":\"controls: GetAvailableControls returned null (tuning initialized? " + (_tuning != null) + ")\"}";
            }
            _controlCount = 0;
            bool first = true;
            foreach (object c in controls)
            {
                Type ct = c.GetType();
                _controlCount++;
                stage = "control " + GetProp(ct, c, "Id");
                if (!first) sb.Append(',');
                first = false;
                AppendControl(sb, c);
            }
        }
        catch (Exception ex)
        {
            return "{\"ok\":false,\"error\":\"" + Escape("controls [" + stage + "]: " + ex.ToString()) + "\"}";
        }

        sb.Append("],\"monitors\":[");
        Trace("snapshot: reading the monitors");
        try
        {
            // The monitor values only become readable once the polling loop runs.
            Dictionary<uint, decimal> values = ReadMonitorValues();
            MethodInfo getMonitors = _monitoringIf.GetMethod("GetAvailableMonitors", Type.EmptyTypes);
            var monitors = getMonitors.Invoke(_monitoring, null) as System.Collections.IEnumerable;
            bool first = true;
            foreach (object m in monitors)
            {
                Type mt = m.GetType();
                uint id = Convert.ToUInt32(GetProp(mt, m, "Id"));
                string name = Convert.ToString(GetProp(mt, m, "Name"));
                string units = Convert.ToString(GetProp(mt, m, "Units"));
                decimal value;
                if (!values.TryGetValue(id, out value))
                {
                    value = ToDec(GetProp(mt, m, "Value"));
                    if (value == 0m)
                    {
                        try
                        {
                            MethodInfo getValue = _monitoringIf.GetMethod("GetValue", new[] { typeof(uint) });
                            if (getValue != null)
                            {
                                value = ToDec(getValue.Invoke(_monitoring, new object[] { id }));
                            }
                        }
                        catch { }
                    }
                }
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"id\":").Append(id);
                sb.Append(",\"name\":\"").Append(Escape(name)).Append('"');
                sb.Append(",\"units\":\"").Append(Escape(units)).Append('"');
                sb.Append(",\"value\":").Append(Num(value));
                sb.Append('}');
            }
        }
        catch (Exception ex)
        {
            return "{\"ok\":false,\"error\":\"" + Escape("monitors: " + ex.Message) + "\"}";
        }

        sb.Append("],\"msrs\":{");
        Trace("snapshot: reading the registers");
        AppendMsrs(sb);

        // The msrs object is closed with a brace. It used to be closed with a
        // square bracket, which made the whole answer unparseable whenever the
        // registers could not be read.
        sb.Append("},\"thermal\":");
        Trace("snapshot: reading the temperature");
        sb.Append(ReadThermal());
        sb.Append(",\"diag\":{");
        AppendDiag(sb);
        sb.Append("}}");
        return sb.ToString();
    }

    /// The short form of the snapshot.
    ///
    /// The full snapshot walks every one of the hundred and eighty odd tuning
    /// controls and every monitor, which takes several seconds. The panel only
    /// needs three controls, a handful of registers and the thermal status,
    /// so this asks for just those. It is the difference between a panel that
    /// keeps up and one that freezes for seconds at a time.
    private static string BuildQuickSnapshot()
    {
        var sb = new StringBuilder(1 << 12);
        sb.Append("{\"ok\":true,\"controls\":[");
        uint[] wanted = { 48, 47, 49, 66, 110 };
        bool first = true;

        // The controls are asked for one by one, but XTU only hands them out
        // once it has built its list of them. Wait for the list, but not for
        // ever: a helper that has already waited a few times is not going to
        // get them by waiting again.
        if (_controlWaits < 3)
        {
            var list = GetControls(6);
            bool ready = list != null && list.GetEnumerator().MoveNext();
            _controlWaits = ready ? 0 : _controlWaits + 1;
        }

        foreach (uint id in wanted)
        {
            object ctl = null;
            try
            {
                MethodInfo getControl = _tuningIf.GetMethod("GetControl", new[] { typeof(uint) });
                if (getControl != null) ctl = getControl.Invoke(_tuning, new object[] { id });
            }
            catch { }
            if (ctl == null) continue;
            if (!first) sb.Append(',');
            first = false;
            AppendControl(sb, ctl);
        }
        sb.Append("],\"monitors\":[],\"msrs\":{");
        AppendMsrs(sb);
        sb.Append("},\"thermal\":");
        sb.Append(ReadThermal());
        sb.Append(",\"diag\":{");
        AppendDiag(sb);
        sb.Append("}}");
        return sb.ToString();
    }

    /// Write one tuning control into the snapshot.
    private static void AppendControl(StringBuilder sb, object c)
    {
        Type ct = c.GetType();
        uint id = Convert.ToUInt32(GetProp(ct, c, "Id"));
        string name = Convert.ToString(GetProp(ct, c, "Name"));
        string units = Convert.ToString(GetProp(ct, c, "Units"));
        decimal active = ToDec(GetProp(ct, c, "ActiveValue"));
        decimal def = ToDec(GetProp(ct, c, "DefaultValue"));
        decimal proposed = ToDec(GetProp(ct, c, "ProposedValue"));
        bool enabled = ToBool(GetProp(ct, c, "Enabled"));
        bool readOnly = ToBool(GetProp(ct, c, "ReadOnly"));
        bool reboot = ToBool(GetProp(ct, c, "RequiresReboot"));
        decimal min = ToDec(InvokeStr(ct, c, "GetMinPossibleValue"));
        decimal max = ToDec(InvokeStr(ct, c, "GetMaxPossibleValue"));

        sb.Append("{\"id\":").Append(id);
        sb.Append(",\"name\":\"").Append(Escape(name)).Append('"');
        sb.Append(",\"units\":\"").Append(Escape(units)).Append('"');
        sb.Append(",\"value\":").Append(Num(active));
        sb.Append(",\"default\":").Append(Num(def));
        sb.Append(",\"proposed\":").Append(Num(proposed));
        sb.Append(",\"min\":").Append(Num(min));
        sb.Append(",\"max\":").Append(Num(max));
        sb.Append(",\"enabled\":").Append(enabled ? "true" : "false");
        sb.Append(",\"readOnly\":").Append(readOnly ? "true" : "false");
        sb.Append(",\"requiresReboot\":").Append(reboot ? "true" : "false");
        sb.Append('}');
    }

    /// Write the interesting registers into the snapshot.
    private static void AppendMsrs(StringBuilder sb)
    {
        try
        {
            if (InitMsr())
            {
                MethodInfo read = FindType("IronCity.HardwareAccess.MsrAccess")
                    .GetMethod("ReadMsr", new[] { typeof(ulong) });
                bool firstMsr = true;
                foreach (ulong addr in InterestingMsrs)
                {
                    try
                    {
                        ulong value = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { addr }));
                        if (!firstMsr) sb.Append(',');
                        firstMsr = false;
                        sb.Append("\"0x").Append(addr.ToString("X")).Append("\":\"")
                          .Append(value.ToString("X16")).Append('"');
                    }
                    catch { }
                }
            }
            else
            {
                sb.Append("\"error\":\"").Append(Escape(_msrError ?? "unavailable")).Append('"');
            }
        }
        catch { }
    }

    /// Write what the helper knows about the state of the XTU connection.
    private static void AppendDiag(StringBuilder sb)
    {
        try
        {
            MethodInfo check = _tuningIf.GetMethod("InitializeCheck", Type.EmptyTypes);
            bool tuningReady = check != null && Truthy(check.Invoke(_tuning, null));
            MethodInfo mcheck = _monitoringIf.GetMethod("InitializeCheck", Type.EmptyTypes);
            bool monitoringReady = mcheck != null && Truthy(mcheck.Invoke(_monitoring, null));
            MethodInfo count = _monitoringIf.GetMethod("GetNumberOfAvailableMonitors", Type.EmptyTypes);
            int monitors = count != null ? Convert.ToInt32(count.Invoke(_monitoring, null)) : -1;
            MethodInfo running = _tuningIf.GetMethod("get_IsAutomatedProcessRunning", Type.EmptyTypes);
            bool automated = running != null && Truthy(running.Invoke(_tuning, null));
            sb.Append("\"tuningReady\":").Append(tuningReady ? "true" : "false");
            sb.Append(",\"monitoringReady\":").Append(monitoringReady ? "true" : "false");
            sb.Append(",\"monitorCount\":").Append(monitors);
            sb.Append(",\"automatedProcess\":").Append(automated ? "true" : "false");
            sb.Append(",\"hardwareCount\":").Append(_hardwareCount);
            sb.Append(",\"systemInfoCount\":").Append(_systemInfoCount);
            sb.Append(",\"mode\":\"").Append(Escape(_mode)).Append('"');
            sb.Append(",\"controlCount\":").Append(_controlCount);
            if (_controlCount == 0)
            {
                sb.Append(",\"note\":\"XTU returned no tuning controls; the helper will be started again, and the XTU service may need a restart, or the client may need to run elevated\"");
            }
        }
        catch (Exception ex)
        {
            sb.Append("\"error\":\"").Append(Escape(ex.Message)).Append('"');
        }
    }

    /// Check that a string is a well formed JSON object.
    ///
    /// The answers are put together by hand here, so a stray bracket turns the
    /// whole answer into something the reader on the other side cannot parse.
    /// The check runs over the finished string, so it catches that.
    private static bool IsWellFormedJson(string text)
    {
        int index = 0;
        try
        {
            SkipJsonSpace(text, ref index);
            if (!ReadJsonValue(text, ref index, 0)) return false;
            SkipJsonSpace(text, ref index);
            return index == text.Length;
        }
        catch
        {
            return false;
        }
    }

    private static void SkipJsonSpace(string text, ref int index)
    {
        while (index < text.Length && (text[index] == ' ' || text[index] == '\t' ||
                                       text[index] == '\r' || text[index] == '\n')) index++;
    }

    private static bool ReadJsonValue(string text, ref int index, int depth)
    {
        if (depth > 100) return false;
        if (index >= text.Length) return false;
        char c = text[index];
        if (c == '{')
        {
            index++;
            SkipJsonSpace(text, ref index);
            if (index < text.Length && text[index] == '}') { index++; return true; }
            while (true)
            {
                SkipJsonSpace(text, ref index);
                if (index >= text.Length || text[index] != '"') return false;
                if (!ReadJsonString(text, ref index)) return false;
                SkipJsonSpace(text, ref index);
                if (index >= textLength(text) || text[index] != ':') return false;
                index++;
                SkipJsonSpace(text, ref index);
                if (!ReadJsonValue(text, ref index, depth + 1)) return false;
                SkipJsonSpace(text, ref index);
                if (index >= text.Length) return false;
                if (text[index] == ',') { index++; continue; }
                if (text[index] == '}') { index++; return true; }
                return false;
            }
        }
        if (c == '[')
        {
            index++;
            SkipJsonSpace(text, ref index);
            if (index < text.Length && text[index] == ']') { index++; return true; }
            while (true)
            {
                SkipJsonSpace(text, ref index);
                if (!ReadJsonValue(text, ref index, depth + 1)) return false;
                SkipJsonSpace(text, ref index);
                if (index >= text.Length) return false;
                if (text[index] == ',') { index++; continue; }
                if (text[index] == ']') { index++; return true; }
                return false;
            }
        }
        if (c == '"') return ReadJsonString(text, ref index);
        if (c == 't' && index + 4 <= text.Length && text.Substring(index, 4) == "true") { index += 4; return true; }
        if (c == 'f' && index + 5 <= text.Length && text.Substring(index, 5) == "false") { index += 5; return true; }
        if (c == 'n' && index + 4 <= text.Length && text.Substring(index, 4) == "null") { index += 4; return true; }
        // A number.
        int start = index;
        while (index < text.Length && (char.IsDigit(text[index]) || text[index] == '-' ||
               text[index] == '+' || text[index] == '.' || text[index] == 'e' || text[index] == 'E'))
        {
            index++;
        }
        return index > start;
    }

    private static int textLength(string text)
    {
        return text.Length;
    }

    private static bool ReadJsonString(string text, ref int index)
    {
        // The opening quote.
        index++;
        while (index < text.Length)
        {
            char c = text[index];
            if (c == '"') { index++; return true; }
            if (c == '\\')
            {
                index++;
                if (index >= text.Length) return false;
                index++;
                continue;
            }
            index++;
        }
        return false;
    }

    // --------------------------------------------------------------- probing

    /// Ask XTU about a handful of controls and monitors by id, without
    /// depending on the enumeration working.
    private static string Probe()
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"controls\":[");
        uint[] controlIds = { 48, 47, 49, 66, 110 };
        bool first = true;
        foreach (uint id in controlIds)
        {
            try
            {
                MethodInfo getControl = _tuningIf.GetMethod("GetControl", new[] { typeof(uint) });
                object ctl = getControl.Invoke(_tuning, new object[] { id });
                if (ctl == null)
                {
                    if (!first) sb.Append(',');
                    first = false;
                    sb.Append("{\"id\":").Append(id).Append(",\"present\":false}");
                    continue;
                }
                Type ct = ctl.GetType();
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"id\":").Append(id);
                sb.Append(",\"present\":true");
                sb.Append(",\"name\":\"").Append(Escape(Convert.ToString(GetProp(ct, ctl, "Name")))).Append('"');
                sb.Append(",\"units\":\"").Append(Escape(Convert.ToString(GetProp(ct, ctl, "Units")))).Append('"');
                sb.Append(",\"value\":").Append(Num(ToDec(GetProp(ct, ctl, "ActiveValue"))));
                sb.Append(",\"min\":").Append(Num(ToDec(InvokeStr(ct, ctl, "GetMinPossibleValue"))));
                sb.Append(",\"max\":").Append(Num(ToDec(InvokeStr(ct, ctl, "GetMaxPossibleValue"))));
                sb.Append(",\"readOnly\":").Append(ToBool(GetProp(ct, ctl, "ReadOnly")) ? "true" : "false");
                sb.Append('}');
            }
            catch (Exception ex)
            {
                if (!first) sb.Append(',');
                first = false;
                Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
                sb.Append("{\"id\":").Append(id).Append(",\"error\":\"").Append(Escape(inner.Message)).Append("\"}");
            }
        }
        sb.Append("],\"monitors\":[");
        uint[] monitorIds = { 2701131777, 2768240653, 1000, 1001, 1002, 4, 3 };
        first = true;
        foreach (uint id in monitorIds)
        {
            try
            {
                MethodInfo getValue = _monitoringIf.GetMethod("GetValue", new[] { typeof(uint) });
                decimal value = ToDec(getValue.Invoke(_monitoring, new object[] { id }));
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"id\":").Append(id).Append(",\"value\":").Append(Num(value)).Append('}');
            }
            catch (Exception ex)
            {
                if (!first) sb.Append(',');
                first = false;
                Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
                sb.Append("{\"id\":").Append(id).Append(",\"error\":\"").Append(Escape(inner.Message)).Append("\"}");
            }
        }
        sb.Append("]}");
        return sb.ToString();
    }

    private static Dictionary<uint, decimal> ReadMonitorValues()
    {
        var result = new Dictionary<uint, decimal>();
        Type mt = _monitoringIf;

        MethodInfo getValues = mt.GetMethod("GetValues", Type.EmptyTypes);

        try
        {
            if (getValues == null) return result;
            object v = getValues.Invoke(_monitoring, null);
            if (v == null) return result;
            // IReadOnlyDictionary does not implement IDictionary, so walk
            // the key/value pairs reflectively.
            foreach (object entry in (System.Collections.IEnumerable)v)
            {
                Type et = entry.GetType();
                object k = et.GetProperty("Key").GetValue(entry, null);
                object val = et.GetProperty("Value").GetValue(entry, null);
                try { result[Convert.ToUInt32(k)] = Convert.ToDecimal(val, CultureInfo.InvariantCulture); }
                catch { }
            }
        }
        catch { }
        return result;
    }

    /// The types inside the XTU assemblies, optionally filtered by name.
    private static string ListTypes(string filter)
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"types\":[");
        bool first = true;
        foreach (Assembly a in AppDomain.CurrentDomain.GetAssemblies())
        {
            string location = "";
            try { location = a.Location; } catch { }
            if (location.Length == 0 ||
                location.IndexOf("Extreme Tuning Utility", StringComparison.OrdinalIgnoreCase) < 0)
            {
                continue;
            }
            Type[] types;
            try { types = a.GetTypes(); } catch { continue; }
            foreach (Type t in types)
            {
                string full = t.FullName ?? t.Name;
                if (filter.Length > 0 && full.IndexOf(filter, StringComparison.OrdinalIgnoreCase) < 0)
                {
                    continue;
                }
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"assembly\":\"").Append(Escape(Path.GetFileName(location)))
                  .Append("\",\"name\":\"").Append(Escape(full))
                  .Append("\",\"kind\":\"").Append(Kind(t)).Append("\"}");
            }
        }
        sb.Append("]}");
        return sb.ToString();
    }

    private static string Kind(Type t)
    {
        if (t.IsInterface) return "interface";
        if (t.IsEnum) return "enum";
        if (t.IsValueType) return "struct";
        return "class";
    }

    /// Everything about one type: its methods, fields and properties.
    private static string DumpType(string name)
    {
        Type t = FindType(name);
        if (t == null) return "{\"ok\":false,\"error\":\"no such type: " + Escape(name) + "\"}";
        const BindingFlags flags = BindingFlags.Public | BindingFlags.NonPublic |
                                  BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly;
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"name\":\"").Append(Escape(t.FullName))
          .Append("\",\"kind\":\"").Append(Kind(t)).Append("\",\"methods\":[");
        bool first = true;
        foreach (MethodInfo m in t.GetMethods(flags))
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append("\"").Append(m.Name).Append('(');
            ParameterInfo[] ps = m.GetParameters();
            for (int i = 0; i < ps.Length; i++)
            {
                if (i > 0) sb.Append(',');
                sb.Append(ps[i].ParameterType.Name).Append(' ').Append(ps[i].Name);
            }
            sb.Append(") -> ").Append(m.ReturnType.Name).Append('"');
        }
        sb.Append("],\"fields\":[");
        first = true;
        foreach (FieldInfo f in t.GetFields(flags))
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append("{\"name\":\"").Append(Escape(f.Name))
              .Append("\",\"type\":\"").Append(f.FieldType.Name).Append("\"}");
        }
        sb.Append("],\"properties\":[");
        first = true;
        foreach (PropertyInfo p in t.GetProperties(flags))
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append("{\"name\":\"").Append(Escape(p.Name))
              .Append("\",\"type\":\"").Append(p.PropertyType.Name).Append("\"}");
        }
        sb.Append("]}");
        return sb.ToString();
    }

    /// Read an MSR through XTU's own field list.
    ///
    /// The field list knows which register each reading comes from, so this
    /// is the way to reach the ones the driver handles specially, such as
    /// the package temperature.
    private static string ReadMsrField(string name)
    {
        if (!InitMsr())
        {
            return "{\"ok\":false,\"error\":\"msr unavailable: " + Escape(_msrError) + "\"}";
        }
        Type enumType = FindType("IronCity.Common.MsrFieldId");
        if (enumType == null) return "{\"ok\":false,\"error\":\"no MsrFieldId\"}";
        object field = null;
        string matched = "";
        foreach (string part in name.Split(','))
        {
            try
            {
                field = Enum.Parse(enumType, part.Trim(), true);
                matched = part.Trim();
                break;
            }
            catch { }
        }
        if (field == null)
        {
            return "{\"ok\":false,\"error\":\"unknown field: " + Escape(name) + "\"}";
        }
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"field\":\"").Append(Escape(matched)).Append("\",\"value\":");
        try
        {
            MethodInfo read = _msrAccess.GetType().GetMethod("ReadMsr", new[] { enumType });
            object value = read.Invoke(_msrAccess, new object[] { field });
            sb.Append(Convert.ToString(value, CultureInfo.InvariantCulture));
        }
        catch (Exception ex)
        {
            Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
            sb.Append("null,\"error\":\"").Append(Escape(inner.Message)).Append('"');
        }
        // Say where the reading comes from, so that it is clear how the
        // driver decodes it.
        try
        {
            MethodInfo getInfo = _msrAccess.GetType().GetMethod("GetFieldInfo", new[] { enumType });
            object info = getInfo.Invoke(_msrAccess, new object[] { field });
            if (info != null)
            {
                Type it = info.GetType();
                sb.Append(",\"address\":\"0x").Append(Convert.ToUInt64(Text(it, info, "Address"), 16).ToString("X"))
                  .Append("\",\"offset\":").Append(Text(it, info, "Offset"))
                  .Append(",\"length\":").Append(Text(it, info, "Length"))
                  .Append(",\"name\":\"").Append(Escape(Text(it, info, "Name"))).Append('"');
            }
        }
        catch { }
        sb.Append('}');
        return sb.ToString();
    }

    /// The CPU information the driver can be asked for.
    private static string CpuInfo(string fnText, string subText)
    {
        if (!InitMsr())
        {
            return "{\"ok\":false,\"error\":\"msr unavailable: " + Escape(_msrError) + "\"}";
        }
        uint fn, sub;
        if (!uint.TryParse(fnText, out fn) || !uint.TryParse(subText, out sub))
        {
            return "{\"ok\":false,\"error\":\"bad function or subfunction\"}";
        }
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"items\":[");
        try
        {
            MethodInfo read = _msrAccess.GetType()
                .GetMethod("ReadCpuInfoRetrieve", new[] { typeof(uint), typeof(uint) });
            var list = read.Invoke(_msrAccess, new object[] { fn, sub }) as System.Collections.IEnumerable;
            bool first = true;
            if (list != null)
            {
                foreach (object item in list)
                {
                    Type it = item.GetType();
                    if (!first) sb.Append(',');
                    first = false;
                    sb.Append("{\"type\":\"").Append(Escape(Text(it, item, "CpuInfoType")))
                      .Append("\",\"index\":\"").Append(Escape(Text(it, item, "Index")))
                      .Append("\",\"value\":\"").Append(Escape(Text(it, item, "Value"))).Append("\"}");
                }
            }
        }
        catch (Exception ex)
        {
            Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
            sb.Append("],\"error\":\"").Append(Escape(inner.Message)).Append("\"}");
            return sb.ToString();
        }
        sb.Append("]}");
        return sb.ToString();
    }

    /// Look for CPU information across the usual function numbers.
    private static string CpuInfoScan()
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"found\":[");
        bool first = true;
        for (uint fn = 0; fn <= 0x20; fn++)
        {
            for (uint sub = 0; sub <= 0x08; sub++)
            {
                string answer = CpuInfo(fn.ToString(), sub.ToString());
                if (answer.IndexOf("\"items\":[]") >= 0 || answer.IndexOf("\"error\"") >= 0) continue;
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"fn\":").Append(fn).Append(",\"sub\":").Append(sub)
                  .Append(",\"answer\":").Append(answer).Append('}');
            }
        }
        sb.Append("]}");
        return sb.ToString();
    }

    /// The package temperature, worked out from the thermal status register.
    ///
    /// The CPU reports the temperature as a margin from its own maximum, so
    /// the maximum has to be read as well. Both come from XTU's own field
    /// list, which knows which registers to ask for and how to read them.
    /// Measured on this machine: the margin is 46 at an idle 54 C, and 15
    /// under a full load of 85 C.
    ///
    /// The register belongs to the core that the reading thread is on, and
    /// the cores of this machine differ by twenty to thirty degrees while it
    /// is working. The reading therefore jumps about, and that is what it
    /// says, so it is shown as it is.
    ///
    /// The readings that come straight after the driver has been opened are
    /// the exception: they have come back at 92 C on a machine whose cores
    /// were at 50 C. Two readings are therefore used only to warm the driver
    /// up, and the temperature is reported from the third onwards. The
    /// helper reads once while it starts up, so the first reading it reports
    /// is the second one, and that is the one that has to be thrown away.
    private static string ReadThermal()
    {
        try
        {
            if (!InitMsr()) return "null";
            Type enumType = FindType("IronCity.Common.MsrFieldId");
            if (enumType == null) return "null";
            MethodInfo read = _msrAccess.GetType().GetMethod("ReadMsr", new[] { enumType });
            if (read == null) return "null";

            object statusField = Enum.Parse(enumType, "IA32ThermStatus", true);
            object targetField = Enum.Parse(enumType, "IA32TemperatureTarget", true);

            if (_thermalReads < 2)
            {
                // Warm the driver up and throw the answer away.
                read.Invoke(_msrAccess, new object[] { targetField });
                read.Invoke(_msrAccess, new object[] { statusField });
                _thermalReads++;
                return "null";
            }
            _thermalReads++;

            ulong target = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { targetField }));
            ulong status = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { statusField }));

            // The margin from the maximum lives in bits 22:16.
            long margin = (long)((status >> 16) & 0x7F);
            long temp = (long)target - margin;
            if (temp < 0 || temp > 150) return "null";

            // Bit 0 says the processor is throttling right now, and bit 1 is
            // the sticky log: it stays set once the processor has throttled at
            // all. The sticky bit cannot be cleared from here, so the caller
            // watches it for the change instead.
            bool throttling = (status & 1) != 0;
            bool throttleLog = (status & 2) != 0;

            return "{\"tj_max\":" + target + ",\"package_temp\":" + temp
                 + ",\"margin\":" + margin
                 + ",\"throttling\":" + (throttling ? "true" : "false")
                 + ",\"throttle_log\":" + (throttleLog ? "true" : "false")
                 + ",\"status\":\"0x" + status.ToString("X16") + "\"}";
        }
        catch
        {
            return "null";
        }
    }

    // ----------------------------------------------------------------- apply

    /// Everything XTU knows about the machine, as a flat list.
    ///
    /// Some of the readings that the applet wants (the TjMax of the CPU, for
    /// one) are only available here rather than as a monitor.
    private static string SystemInfo()
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"items\":[");
        try
        {
            MethodInfo getInfo = _library.GetType().GetMethod("GetAvailableSystemInfo", Type.EmptyTypes);
            var info = getInfo.Invoke(_library, null) as System.Collections.IEnumerable;
            if (info == null) return "{\"ok\":false,\"error\":\"no system information\"}";
            bool first = true;
            foreach (object item in info)
            {
                Type it = item.GetType();
                string id = Text(it, item, "Id");
                string name = Text(it, item, "Name");
                string value = Text(it, item, "Value");
                if (string.IsNullOrEmpty(name))
                {
                    // Fall back to the whole item, so that nothing is lost.
                    value = item.ToString();
                }
                if (!first) sb.Append(',');
                first = false;
                sb.Append("{\"id\":\"").Append(Escape(id))
                  .Append("\",\"name\":\"").Append(Escape(name))
                  .Append("\",\"value\":\"").Append(Escape(value)).Append("\"}");
            }
        }
        catch (Exception ex)
        {
            return "{\"ok\":false,\"error\":\"" + Escape(ex.Message) + "\"}";
        }
        sb.Append("]}");
        return sb.ToString();
    }

    /// The text of one property, by name.
    private static string Text(Type t, object instance, string name)
    {
        PropertyInfo p = t.GetProperty(name, BindingFlags.Public | BindingFlags.Instance);
        if (p == null)
        {
            foreach (PropertyInfo candidate in t.GetProperties())
            {
                if (string.Equals(candidate.Name, name, StringComparison.OrdinalIgnoreCase))
                {
                    p = candidate;
                    break;
                }
            }
        }
        if (p == null) return "";
        try
        {
            object v = p.GetValue(instance, null);
            return v == null ? "" : Convert.ToString(v, CultureInfo.InvariantCulture);
        }
        catch { return ""; }
    }

    /// What the monitors say, and what goes wrong when they are asked.
    ///
    /// Every monitor that comes back as zero is listed along with the reason,
    /// so that a sensor the CPU does not publish can be told apart from one
    /// that would work but is not being polled.
    private static string MonitorDetail()
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"startError\":\"")
          .Append(Escape(_monitorStartError ?? "")).Append("\",\"items\":[");
        try
        {
            MethodInfo getMonitors = _monitoringIf.GetMethod("GetAvailableMonitors", Type.EmptyTypes);
            var monitors = getMonitors.Invoke(_monitoring, null) as System.Collections.IEnumerable;
            MethodInfo getValue = _monitoringIf.GetMethod("GetValue", new[] { typeof(uint) });
            bool first = true;
            if (monitors != null)
            {
                foreach (object m in monitors)
                {
                    Type mt = m.GetType();
                    uint id = 0;
                    try { id = Convert.ToUInt32(Text(mt, m, "Id")); } catch { }
                    string name = Text(mt, m, "Name");
                    string units = Text(mt, m, "Units");
                    string value = "";
                    string error = "";
                    try
                    {
                        object v = getValue.Invoke(_monitoring, new object[] { id });
                        value = v == null ? "null" : Convert.ToString(v, CultureInfo.InvariantCulture);
                    }
                    catch (Exception ex)
                    {
                        error = ex.InnerException != null ? ex.InnerException.Message : ex.Message;
                    }
                    if (!first) sb.Append(',');
                    first = false;
                    sb.Append("{\"id\":").Append(id)
                      .Append(",\"name\":\"").Append(Escape(name))
                      .Append("\",\"units\":\"").Append(Escape(units))
                      .Append("\",\"value\":\"").Append(Escape(value))
                      .Append("\",\"error\":\"").Append(Escape(error)).Append("\"}");
                }
            }
        }
        catch (Exception ex)
        {
            return "{\"ok\":false,\"error\":\"" + Escape(ex.Message) + "\"}";
        }
        sb.Append("]}");
        return sb.ToString();
    }

    private static string ApplyControl(string idText, string valueText)
    {
        uint id;
        decimal value;
        if (!uint.TryParse(idText, out id)) return "{\"ok\":false,\"error\":\"bad control id\"}";
        if (!decimal.TryParse(valueText, NumberStyles.Float, CultureInfo.InvariantCulture, out value))
            return "{\"ok\":false,\"error\":\"bad value\"}";

        Type tt = _tuningIf;
        try
        {
            // Validate against what XTU says the control accepts.
            MethodInfo getControl = tt.GetMethod("GetControl", new[] { typeof(uint) });
            object ctl = getControl.Invoke(_tuning, new object[] { id });
            if (ctl == null) return "{\"ok\":false,\"error\":\"no such control: " + id + "\"}";
            Type ct = ctl.GetType();
            if (ToBool(GetProp(ct, ctl, "ReadOnly")))
                return "{\"ok\":false,\"error\":\"control " + id + " is read only\"}";

            // XTU refuses a proposal whose value is already in effect and says
            // so with a general code of "did not attempt". There is nothing to
            // do in that case, so it is reported as a success that changed
            // nothing rather than as a failure.
            decimal current = ToDec(GetProp(ct, ctl, "ActiveValue"));
            if (current == value)
                return "{\"ok\":true,\"id\":" + id + ",\"value\":" + Num(value)
                     + ",\"unchanged\":true}";

            Type proposalType = FindType("Intel.Overclocking.SDK.Tuning.ClientTuningProposal");
            object proposal = Activator.CreateInstance(proposalType);
            SetProposalValue(proposalType, proposal, "Id", id);
            SetProposalValue(proposalType, proposal, "Value", value);

            Type listType = typeof(List<>).MakeGenericType(proposalType);
            var proposals = (System.Collections.IList)Activator.CreateInstance(listType);
            proposals.Add(proposal);

            MethodInfo propose = tt.GetMethod("ProposeChange");
            var args = new object[] { proposals, null, false, false, false };
            object proposeResult = propose.Invoke(_tuning, args);
            bool requiresReboot = (bool)args[2];

            bool proposed = Truthy(proposeResult);
            if (!proposed)
            {
                return "{\"ok\":false,\"error\":\"propose rejected: " + Escape(Describe(proposeResult)) + "\"}";
            }

            MethodInfo apply = tt.GetMethod("ApplyChanges", new[] { typeof(bool) });
            object applyResult = apply.Invoke(_tuning, new object[] { false });
            if (!Truthy(applyResult))
            {
                return "{\"ok\":false,\"error\":\"apply rejected: " + Escape(Describe(applyResult)) + "\"}";
            }

            return "{\"ok\":true,\"id\":" + id + ",\"value\":" + Num(value)
                 + ",\"requiresReboot\":" + (requiresReboot ? "true" : "false") + "}";
        }
        catch (TargetInvocationException tie)
        {
            Exception inner = tie.InnerException ?? tie;
            return "{\"ok\":false,\"error\":\"" + Escape(inner.Message) + "\"}";
        }
        catch (Exception ex)
        {
            return "{\"ok\":false,\"error\":\"" + Escape(ex.Message) + "\"}";
        }
    }

    private static void SetProposalValue(Type proposalType, object proposal, string name, object value)
    {
        PropertyInfo p = proposalType.GetProperty(name, BindingFlags.Public | BindingFlags.Instance);
        if (p != null && p.CanWrite)
        {
            p.SetValue(proposal, value, null);
            return;
        }
        FieldInfo f = proposalType.GetField("<" + name + ">k__BackingField",
            BindingFlags.NonPublic | BindingFlags.Instance);
        if (f != null)
        {
            f.SetValue(proposal, value);
            return;
        }
        throw new InvalidOperationException("cannot set proposal field " + name);
    }

    // ------------------------------------------------------------------ msr

    /// The shape of the two libraries, so that a mismatch is easy to see.
    private static string Signatures()
    {
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"tuning\":[");
        bool first = true;
        foreach (MethodInfo m in _tuningIf.GetMethods())
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append('"').Append(m.Name).Append('(');
            ParameterInfo[] ps = m.GetParameters();
            for (int i = 0; i < ps.Length; i++)
            {
                if (i > 0) sb.Append(',');
                sb.Append(ps[i].ParameterType.Name).Append(' ').Append(ps[i].Name);
            }
            sb.Append(") -> ").Append(m.ReturnType.Name);
        }
        sb.Append("],\"monitoring\":[");
        first = true;
        foreach (MethodInfo m in _monitoringIf.GetMethods())
        {
            if (!first) sb.Append(',');
            first = false;
            sb.Append('"').Append(m.Name).Append('(');
            ParameterInfo[] ps = m.GetParameters();
            for (int i = 0; i < ps.Length; i++)
            {
                if (i > 0) sb.Append(',');
                sb.Append(ps[i].ParameterType.Name).Append(' ').Append(ps[i].Name);
            }
            sb.Append(") -> ").Append(m.ReturnType.Name);
        }
        sb.Append("]}");
        return sb.ToString();
    }

    /// Read one register twice, a fixed time apart.
    ///
    /// The energy counters are what the package power is worked out from, and
    /// the rate only means something over a known interval.
    private static string MsrDelta(string addressText, string msText)
    {
        ulong address;
        string bare = addressText.StartsWith("0x", StringComparison.OrdinalIgnoreCase)
            ? addressText.Substring(2)
            : addressText;
        if (!ulong.TryParse(bare, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out address))
            return "{\"ok\":false,\"error\":\"bad register address\"}";
        int milliseconds;
        if (!int.TryParse(msText, out milliseconds) || milliseconds < 0 || milliseconds > 60000)
            return "{\"ok\":false,\"error\":\"bad interval\"}";

        if (!InitMsr())
            return "{\"ok\":false,\"error\":\"" + Escape(_msrError ?? "unavailable") + "\"}";
        MethodInfo read = FindType("IronCity.HardwareAccess.MsrAccess")
            .GetMethod("ReadMsr", new[] { typeof(ulong) });
        ulong before = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { address }));
        Stopwatch watch = Stopwatch.StartNew();
        System.Threading.Thread.Sleep(milliseconds);
        watch.Stop();
        ulong after = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { address }));

        return "{\"ok\":true,\"address\":\"0x" + address.ToString("X")
             + "\",\"before\":\"" + before.ToString("X16")
             + "\",\"after\":\"" + after.ToString("X16")
             + "\",\"delta\":" + ((after - before) & 0xFFFF_FFFFUL).ToString()
             + ",\"elapsed_ms\":" + watch.ElapsedMilliseconds + "}";
    }

    private static readonly ulong[] InterestingMsrs = {
        0x1AC, // IA32_TEMPERATURE_TARGET (TjMax)
        0x19C, // IA32_THERM_STATUS (current temperature margin)
        0x1B1, // IA32_PACKAGE_THERM_STATUS
        0x606, // MSR_RAPL_POWER_UNIT (the scale of the energy counters)
        0x611, // MSR_PKG_ENERGY_STATUS (the package energy counter)
        0x610, // MSR_PKG_POWER_LIMIT (PL1, PL2 and the time window)
        0x774, // MSR_IA32_PERF_CTL (the energy performance preference lives here)
        0x38F, // MSR_IA32_PERF_GLOBAL_CTRL
    };

    private static bool InitMsr()
    {
        if (_msrAccess != null) return true;
        if (_msrError != null) return false;
        try
        {
            // XTU's own dependency injection container is not available outside
            // its service, so the chain is wired up by hand:
            //   NativeMethodsWrapper -> MsrDriverWrapper -> MsrService -> MsrAccess
            Type nativeType = FindType("IronCity.Common.NativeMethodsWrapper");
            Type wrapperType = FindType("IronCity.Common.MsrDriverWrapper");
            Type serviceType = FindType("IronCity.HardwareServices.MsrService");
            Type accessType = FindType("IronCity.HardwareAccess.MsrAccess");
            if (nativeType == null || wrapperType == null || serviceType == null || accessType == null)
            {
                _msrError = "the XTU hardware access assemblies were not found";
                return false;
            }

            object native = Activator.CreateInstance(nativeType);
            object wrapper = Construct(wrapperType, native);
            object service = Construct(serviceType, wrapper);
            _msrAccess = Construct(accessType, service);
            return true;
        }
        catch (Exception ex)
        {
            Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
            _msrError = inner.Message;
            return false;
        }
    }

    /// Build an object with the single constructor that accepts `argument`.
    private static object Construct(Type type, object argument)
    {
        foreach (ConstructorInfo ci in type.GetConstructors())
        {
            ParameterInfo[] ps = ci.GetParameters();
            if (ps.Length == 1 && ps[0].ParameterType.IsInstanceOfType(argument))
            {
                return ci.Invoke(new object[] { argument });
            }
        }
        throw new InvalidOperationException("no usable constructor on " + type.FullName);
    }

    private static string ReadMsr(string addrText)
    {
        ulong addr;
        if (!ulong.TryParse(addrText, NumberStyles.HexNumber, CultureInfo.InvariantCulture, out addr))
        {
            return "{\"ok\":false,\"error\":\"bad msr address\"}";
        }
        if (!InitMsr())
        {
            return "{\"ok\":false,\"error\":\"msr unavailable: " + Escape(_msrError) + "\"}";
        }
        try
        {
            MethodInfo read = FindType("IronCity.HardwareAccess.MsrAccess")
                .GetMethod("ReadMsr", new[] { typeof(ulong) });
            ulong value = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { addr }));
            return "{\"ok\":true,\"address\":\"0x" + addr.ToString("X") + "\",\"value\":\"" +
                   value.ToString("X16") + "\"}";
        }
        catch (Exception ex)
        {
            Exception inner = ex is TargetInvocationException && ex.InnerException != null ? ex.InnerException : ex;
            return "{\"ok\":false,\"error\":\"" + Escape(inner.Message) + "\"}";
        }
    }

    private static string ReadMsrSet()
    {
        if (!InitMsr())
        {
            return "{\"ok\":false,\"error\":\"msr unavailable: " + Escape(_msrError) + "\"}";
        }
        MethodInfo read = FindType("IronCity.HardwareAccess.MsrAccess")
            .GetMethod("ReadMsr", new[] { typeof(ulong) });
        var sb = new StringBuilder();
        sb.Append("{\"ok\":true,\"msrs\":{");
        bool first = true;
        foreach (ulong addr in InterestingMsrs)
        {
            try
            {
                ulong value = Convert.ToUInt64(read.Invoke(_msrAccess, new object[] { addr }));
                if (!first) sb.Append(',');
                first = false;
                sb.Append("\"0x").Append(addr.ToString("X")).Append("\":\"")
                  .Append(value.ToString("X16")).Append('"');
            }
            catch { }
        }
        sb.Append("}}");
        return sb.ToString();
    }

    private static Type FindType(string fullName)
    {
        foreach (Assembly a in AppDomain.CurrentDomain.GetAssemblies())
        {
            try
            {
                Type t = a.GetType(fullName, false);
                if (t != null) return t;
            }
            catch { }
        }
        return null;
    }

    private static bool Truthy(object tuningResult)
    {
        if (tuningResult == null) return false;
        Type t = tuningResult.GetType();
        MethodInfo implicitOp = t.GetMethod("op_Implicit", new[] { t });
        if (implicitOp != null && implicitOp.ReturnType == typeof(bool))
            return (bool)implicitOp.Invoke(tuningResult, new object[] { tuningResult });
        MethodInfo opTrue = t.GetMethod("op_True", new[] { t });
        if (opTrue != null) return (bool)opTrue.Invoke(tuningResult, new object[] { tuningResult });
        return true;
    }

    private static string Describe(object tuningResult)
    {
        if (tuningResult == null) return "unknown";
        try { return tuningResult.ToString(); }
        catch { return "unknown"; }
    }

    // -------------------------------------------------------------- helpers

    private static object GetProp(Type t, object instance, string name)
    {
        PropertyInfo p = t.GetProperty(name, BindingFlags.Public | BindingFlags.Instance);
        if (p == null) return null;
        try { return p.GetValue(instance, null); }
        catch { return null; }
    }

    private static object InvokeStr(Type t, object instance, string name)
    {
        MethodInfo m = t.GetMethod(name, Type.EmptyTypes);
        if (m == null) return null;
        try { return m.Invoke(instance, null); }
        catch { return null; }
    }

    private static decimal ToDec(object o)
    {
        if (o == null) return 0m;
        try { return Convert.ToDecimal(o, CultureInfo.InvariantCulture); }
        catch { return 0m; }
    }

    private static bool ToBool(object o)
    {
        if (o == null) return false;
        if (o is bool) return (bool)o;
        return false;
    }
}
