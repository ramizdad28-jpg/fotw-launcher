// Optional Windows runner check for cancelling the actual Tauri folder picker.
// No desktop-wide searches, focus changes, simulated keys or folder selection.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const {spawn} = require('node:child_process');

const native = String.raw`
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class PreviewPicker {
    private delegate bool Visit(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")] private static extern bool EnumThreadWindows(uint tid, Visit callback, IntPtr data);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] private static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern int GetClassName(IntPtr hwnd, StringBuilder s, int max);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern int GetWindowText(IntPtr hwnd, StringBuilder s, int max);
    [DllImport("user32.dll", SetLastError=true, ExactSpelling=true)] private static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

    private static bool Dialog(IntPtr hwnd, int pid) {
        uint owner;
        if (GetWindowThreadProcessId(hwnd, out owner) == 0 || owner != (uint)pid || !IsWindowVisible(hwnd)) return false;
        StringBuilder name = new StringBuilder(128);
        return GetClassName(hwnd, name, name.Capacity) != 0 && name.ToString() == "#32770";
    }
    private static bool Matches(IntPtr hwnd, int pid, string title) {
        if (!Dialog(hwnd,pid) || !IsWindowEnabled(hwnd)) return false;
        StringBuilder caption = new StringBuilder(512);
        return GetWindowText(hwnd, caption, caption.Capacity) != 0 && caption.ToString() == title;
    }
    private static List<IntPtr> Dialogs(Process app) {
        app.Refresh();
        if (app.HasExited) throw new Exception("Test process exited during picker check");
        List<IntPtr> found = new List<IntPtr>();
        foreach (ProcessThread t in app.Threads) {
            EnumThreadWindows((uint)t.Id, delegate(IntPtr h, IntPtr ignored) {
                if (Dialog(h,app.Id) && !found.Contains(h)) found.Add(h);
                return true;
            }, IntPtr.Zero);
        }
        return found;
    }
    public static void Check(int pid, string file, string title) {
        using (Process app = Process.GetProcessById(pid)) {
            // Hold the original process handle and re-check the live HWND owner
            // immediately before dispatch. Never target by window title alone.
            if (app.Handle == IntPtr.Zero || app.HasExited ||
                !String.Equals(Path.GetFullPath(app.MainModule.FileName), Path.GetFullPath(file),
                               StringComparison.OrdinalIgnoreCase))
                throw new Exception("Unexpected Preview process identity");
            if (Dialogs(app).Count != 0) throw new Exception("Existing dialog in Preview; refusing to act");
            Console.WriteLine("READY");
            Console.Out.Flush();
            if (Console.ReadLine() != "BROWSE") throw new Exception("Picker check not armed");
            Stopwatch timer = Stopwatch.StartNew();
            IntPtr last = IntPtr.Zero;
            bool seen = false;
            while (timer.ElapsedMilliseconds < 12000) {
                List<IntPtr> list = Dialogs(app);
                if (list.Count > 1) throw new Exception("Ambiguous native dialogs in Preview; refusing to act");
                if (list.Count == 1) seen = true;
                if (list.Count == 1 && Matches(list[0],pid,title)) {
                    IntPtr current = list[0];
                    if (current == last) {
                        if (app.HasExited || !Matches(current,pid,title))
                            throw new Exception("Picker identity changed; refusing to act");
                        // WM_COMMAND, IDCANCEL. Exactly one message to this one
                        // validated dialog, without global input or a fallback.
                        if (!PostMessageW(current,0x0111,new IntPtr(2),IntPtr.Zero))
                            throw new Exception("IDCANCEL failed: " + Marshal.GetLastWin32Error());
                        timer.Restart();
                        while (timer.ElapsedMilliseconds < 6000) {
                            Thread.Sleep(100);
                            if (!Dialog(current,pid) && Dialogs(app).Count == 0) {
                                Console.WriteLine("CANCELLED");
                                return;
                            }
                        }
                        throw new Exception("Target picker did not close after IDCANCEL");
                    }
                    last = current;
                } else last = IntPtr.Zero;
                Thread.Sleep(125);
            }
            throw new Exception(seen ? "Picker title or enabled state did not match" : "No visible in-process #32770 picker");
        }
    }
}
`;

module.exports = async function picker({child, page}) {
  assert.equal(process.platform,'win32');
  assert.equal(process.env.GITHUB_ACTIONS,'true');
  assert.equal(process.env.RUNNER_ENVIRONMENT,'github-hosted');
  assert(path.isAbsolute(process.env.RUNNER_TEMP) && path.isAbsolute(process.env.GITHUB_WORKSPACE));
  const file = path.join(process.env.LOCALAPPDATA,'RAMVERIC Launcher','ramveric-launcher.exe');
  assert(Number.isSafeInteger(child.pid) && child.pid > 0 && !child.killed && child.exitCode === null);
  assert(path.isAbsolute(child.spawnfile) && path.relative(file,child.spawnfile) === '', 'Unexpected child EXE');
  const dialog = page.locator('#modal[open]');
  const browse = dialog.locator('#browse-folder');
  const input = dialog.locator('#install-path');
  assert.equal(await dialog.locator('p strong').innerText(),'FallenOfTheWild.exe');
  assert(await browse.isEnabled());
  const before = await input.inputValue();
  const snapshot = () => page.evaluate(async () => {
    const s = await window.__TAURI__.core.invoke('snapshot');
    return [s.library,s.games.find(g => g.id === 'fotw').installed];
  });
  const original = await snapshot();
  const env = {};
  for (const [k,v] of Object.entries(process.env)) {
    if (/^(PATH|SYSTEMROOT|WINDIR|COMSPEC|SYSTEMDRIVE|USERPROFILE|LOCALAPPDATA|PROGRAMFILES|PROGRAMDATA|PSMODULEPATH)$/i.test(k)) env[k] = v;
  }
  Object.assign(env,{
    TEMP:process.env.RUNNER_TEMP, TMP:process.env.RUNNER_TEMP, PICKER_SOURCE:native,
    PREVIEW_PID:String(child.pid), PREVIEW_PATH:file, PICKER_TITLE:'Папка с FallenOfTheWild.exe'
  });
  const ps = path.join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe');
  const command = "$ErrorActionPreference='Stop'; Add-Type -TypeDefinition $env:PICKER_SOURCE; " +
    '[PreviewPicker]::Check([int]$env:PREVIEW_PID,$env:PREVIEW_PATH,$env:PICKER_TITLE)';
  const probe = spawn(ps,['-NoLogo','-NoProfile','-NonInteractive','-Command',command],
    {env,cwd:process.env.RUNNER_TEMP,windowsHide:true,timeout:35000,stdio:'pipe'});
  let output='', errors='';
  const ready = new Promise(resolve => probe.stdout.on('data', chunk => {
    output += chunk.toString();
    if (/^READY\r?$/m.test(output)) resolve();
  }));
  probe.stderr.on('data', chunk => { errors += chunk.toString(); });
  const finished = new Promise((resolve,reject) => {
    probe.once('error',reject);
    probe.stdin.on('error',reject);
    probe.once('close',code => {
      if (code === 0 && /^CANCELLED\r?$/m.test(output)) resolve();
      else reject(new Error('Native picker probe failed (' + code + '): ' + errors.slice(-1600)));
    });
  });
  try {
    await Promise.race([ready,finished]);
    assert(child.exitCode === null && !child.killed && probe.exitCode === null);
    probe.stdin.end('BROWSE\n');
    await Promise.all([finished,browse.click({timeout:20000,noWaitAfter:true})]);
    await dialog.waitFor();
    assert.deepEqual(await snapshot(),original,'Picker cancellation changed the library or linked installation');
    assert.equal(await input.inputValue(),before,'Picker cancellation changed the path');
    assert.equal((await dialog.locator('#link-error').textContent()).trim(),'');
    assert(await browse.isEnabled() && await dialog.locator('#link-confirm').isEnabled());
    console.log('PICKER verified child PID',child.pid,'native #32770 opened and cancelled; paths unchanged');
  } finally {
    if (probe.exitCode === null && !probe.killed) probe.kill();
  }
};
