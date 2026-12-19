"""Exercise the shipped Windows manager executable, TLS trust and native connection window."""
import argparse
import base64
import ctypes as c
from ctypes import wintypes as w
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import ssl
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep
import winreg


def wait(check, seconds=8):
    end = monotonic() + seconds
    while monotonic() < end:
        result = check()
        if result:
            return result
        sleep(.04)
    raise AssertionError("Timed out " + repr(check.__code__.co_consts))


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/admin/v1/auth/session":
            self.send_response(self.server.status)
            self.send_header("Content-Type", self.server.mime)
            self.end_headers()
            self.wfile.write(b'{"ok":false}')
        else:
            self.send_error(404)

    def log_message(self, *_):
        pass


@contextmanager
def server(secure=None):
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as http:
        http.status, http.mime = 401, "application/json; charset=utf-8"
        if secure:
            http.socket = secure.wrap_socket(http.socket, server_side=True)
        thread = Thread(target=http.serve_forever, daemon=True)
        thread.start()
        try:
            yield http
        finally:
            http.shutdown()
            thread.join()


def probe(binary, url, code):
    result = subprocess.run([binary, "--probe", url], cwd=binary.parent, capture_output=True, timeout=15)
    assert result.returncode == code, (url, result.returncode, result.stderr.decode("utf8","replace"))
    return result.stderr.decode("utf8", "replace")


def open_workbench(binary, realm, window, combo, process, user, text):
    import psutil

    # The real app creates its Edge profile by authority. Redirect only this test's fresh
    # profile to a temporary directory, leaving the operator's profiles and settings intact.
    key = 14695981039346656037
    for char in realm:
        key = ((key ^ ord(char)) * 1099511628211) & ((1 << 64) - 1)
    profiles = Path(os.environ["LOCALAPPDATA"]) / "OverField/RealmManager/Profiles"
    profiles.mkdir(parents=True, exist_ok=True)
    link = profiles / f"{key:016x}"
    assert not os.path.lexists(link), "Choose a new test realm port"
    prefs = r"Software\OverField\RealmManager"
    old = {}
    for name in ("Mode", "LocalEndpoint"):
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, prefs) as k:
                old[name] = winreg.QueryValueEx(k, name)
        except FileNotFoundError:
            old[name] = None
    with TemporaryDirectory(prefix="manager-edge-app-", ignore_cleanup_errors=True) as profile:
        subprocess.run(["cmd", "/d", "/c", "mklink", "/J", str(link), profile], check=True, capture_output=True)
        managed = []
        try:
            user.SendMessageW(combo,0x014E,0,0)
            user.SendMessageW(window,0x0111,1001|(1<<16),combo)
            input_buf=c.create_unicode_buffer(realm)
            user.SendMessageW(user.GetDlgItem(window,1002),0x000C,0,c.addressof(input_buf))
            user.PostMessageW(user.GetDlgItem(window,1006),0x00F5,0,0)  # BM_CLICK
            wait(lambda: "已" in text(user.GetDlgItem(window,1005)), seconds=15)
            parents = psutil.Process(process.pid)
            def launched():
                for child in parents.children(recursive=True):
                    try:
                        if "--app="+realm in child.cmdline() and "--user-data-dir="+str(link) in child.cmdline():
                            return child
                    except (psutil.AccessDenied, psutil.NoSuchProcess):
                        continue
            edge = wait(launched,20)
            managed.append(edge)
            # UI Automation inspects the actual page inside the app-mode window. The local
            # realm uses a fresh cookie store so its login form must be the first document.
            automation = """
                Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
                $p = Get-Process -Id $env:OFSF_TEST_EDGE_PID
                $end = (Get-Date).AddSeconds(18)
                $condition = New-Object System.Windows.Automation.PropertyCondition(
                    [System.Windows.Automation.AutomationElement]::NameProperty, '登录管理端')
                while ((Get-Date) -lt $end) {
                    $p.Refresh()
                    if ($p.MainWindowHandle -ne [IntPtr]::Zero) {
                        $root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
                        $button = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
                        if ($button) { exit 0 }
                    }
                    Start-Sleep -Milliseconds 180
                }
                exit 1
            """
            result = subprocess.run(["powershell","-NoProfile","-NonInteractive","-EncodedCommand",
                base64.b64encode(automation.encode("utf-16-le")).decode("ascii")],
                env=dict(os.environ,OFSF_TEST_EDGE_PID=str(edge.pid)),timeout=25,capture_output=True)
            assert result.returncode == 0, "Native Edge window did not expose the realm login form"
            print("PASS connected native window opened an isolated Edge/Chrome app showing the Rust administrator login")
        finally:
            for edge in managed:
                try:
                    family = edge.children(recursive=True) + [edge]
                    for child in family:
                        try: child.terminate()
                        except psutil.NoSuchProcess: pass
                    psutil.wait_procs(family,timeout=5)
                except psutil.NoSuchProcess:
                    pass
            if link.is_junction() and link.resolve() == Path(profile).resolve():
                link.rmdir()
            try:
                with winreg.OpenKey(winreg.HKEY_CURRENT_USER,prefs,0,winreg.KEY_READ|winreg.KEY_SET_VALUE) as k:
                    for name, expected in (("Mode","local"),("LocalEndpoint",realm)):
                        try:
                            if winreg.QueryValueEx(k,name)[0] != expected: continue
                            if old[name] is None: winreg.DeleteValue(k,name)
                            else: winreg.SetValueEx(k,name,0,old[name][1],old[name][0])
                        except FileNotFoundError: pass
            except FileNotFoundError: pass


def native_dialogs(binary, realm=None, screenshots=None):
    user = c.WinDLL("user32", use_last_error=True)
    user.SetThreadDpiAwarenessContext.argtypes = [w.HANDLE]
    user.SetThreadDpiAwarenessContext.restype = w.HANDLE
    previous_dpi = user.SetThreadDpiAwarenessContext(-4)  # Match the PMv2 native dialog.
    callback = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    user.EnumWindows.argtypes = [callback, w.LPARAM]
    user.GetWindowThreadProcessId.argtypes = [w.HWND,c.POINTER(w.DWORD)]
    user.GetDlgItem.argtypes = [w.HWND, c.c_int]
    user.GetDlgItem.restype = w.HWND
    user.SendMessageW.argtypes = [w.HWND,w.UINT,w.WPARAM,w.LPARAM]
    user.PostMessageW.argtypes = [w.HWND,w.UINT,w.WPARAM,w.LPARAM]
    user.SetWindowTextW.argtypes = [w.HWND,w.LPCWSTR]
    user.GetWindowTextW.argtypes = [w.HWND,w.LPWSTR,c.c_int]
    user.GetNextDlgTabItem.argtypes = [w.HWND, w.HWND, w.BOOL]
    user.GetNextDlgTabItem.restype = w.HWND
    user.GetWindowLongW.argtypes = [w.HWND,c.c_int]
    user.GetDpiForWindow.argtypes = [w.HWND]
    user.GetWindowRect.argtypes = [w.HWND,c.POINTER(w.RECT)]
    if screenshots:
        screenshots.mkdir(parents=True, exist_ok=True)
        from PIL import ImageGrab
    def capture(hwnd, name):
        if screenshots:
            ImageGrab.grab(window=hwnd).save(screenshots / (name + ".png"))
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = 4 if screenshots else 0  # SW_SHOWNOACTIVATE for render checks
    process = subprocess.Popen([binary], cwd=binary.parent, startupinfo=startup)
    def dialog_with(control):
        found=[]
        @callback
        def each(hwnd, _):
            pid=w.DWORD()
            user.GetWindowThreadProcessId(hwnd,c.byref(pid))
            if pid.value == process.pid and user.GetDlgItem(hwnd,control):
                found.append(hwnd)
            return True
        user.EnumWindows(each,0)
        return found[0] if found else None
    def text(hwnd):
        buf=c.create_unicode_buffer(2048)
        user.SendMessageW(hwnd, 0x000D, len(buf), c.addressof(buf))  # WM_GETTEXT, system marshalled
        return buf.value
    try:
        window = wait(lambda: dialog_with(1006))
        combo = user.GetDlgItem(window,1001)
        saved = None
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\OverField\RealmManager") as key:
                entry, kind = winreg.QueryValueEx(key, "Mode")
                if kind == winreg.REG_SZ:
                    saved = entry
        except FileNotFoundError:
            pass
        expected = {"local": 0, "ssh": 2}.get(saved, 1)
        assert user.SendMessageW(combo, 0x0147, 0, 0) == expected, "Unexpected startup connection mode"
        address = user.GetDlgItem(window,1002)
        action = user.GetDlgItem(window,1006)
        status = user.GetDlgItem(window,1005)
        title = user.GetDlgItem(window,1007)
        def bounds(hwnd):
            rect = w.RECT()
            assert user.GetWindowRect(hwnd, c.byref(rect))
            return rect
        assert bounds(title).bottom <= bounds(combo).top < bounds(address).top
        assert bounds(address).bottom <= bounds(status).top < bounds(action).top
        print(f"PASS connection form geometry at {user.GetDpiForWindow(window)} DPI")
        def select(mode):
            user.SendMessageW(combo,0x014E,mode,0)
            user.SendMessageW(window,0x0111,1001|(1<<16),combo)
        def set_address(value):
            buffer = c.create_unicode_buffer(value)
            assert user.SendMessageW(address, 0x000C, 0, c.addressof(buffer))  # WM_SETTEXT
        select(1)
        assert user.GetNextDlgTabItem(window,combo,False) == address
        assert user.GetNextDlgTabItem(window,address,False) == action
        assert user.SendMessageW(window,0x400,0,0) & 0xffff == 1006  # DM_GETDEFID
        draft = "https://realm.example.org:18443"
        set_address(draft)
        select(0)
        select(1)
        assert text(address) == draft and text(status) == "等待连接"
        capture(window, "https")
        if screenshots:
            monitor_callback = c.WINFUNCTYPE(w.BOOL, w.HANDLE, w.HDC, c.POINTER(w.RECT), w.LPARAM)
            monitors = []
            @monitor_callback
            def collect(_, __, area, ___):
                monitors.append((area.contents.left, area.contents.top))
                return True
            user.EnumDisplayMonitors(None,None,collect,0)
            user.SetWindowPos.argtypes = [w.HWND,w.HWND,c.c_int,c.c_int,c.c_int,c.c_int,w.UINT]
            original = bounds(window)
            for x,y in monitors:
                assert user.SetWindowPos(window,None,x+40,y+40,0,0,0x15)  # Only move our test dialog.
                user.SendMessageW(window,0,0,0)  # Flush its DPI/layout messages.
                dpi = user.GetDpiForWindow(window)
                assert bounds(title).bottom <= bounds(combo).top < bounds(address).top
                assert bounds(address).bottom <= bounds(status).top < bounds(action).top
                capture(window, f"https-{dpi}dpi")
                print(f"PASS live monitor geometry at {dpi} DPI")
            user.SetWindowPos(window,None,original.left,original.top,0,0,0x15)
        for mode, invalid in [(0,"http://example.invalid:18882"),(1,"http://127.0.0.1:18882")]:
            select(mode)
            buf=c.create_unicode_buffer(invalid)
            user.SendMessageW(user.GetDlgItem(window,1002),0x000C,0,c.addressof(buf))
            user.PostMessageW(window,0x0111,1006,0)
            wait(lambda: "HTTPS" in text(status))
        with server() as http:
            http.status = 503
            select(0)
            set_address(f"http://127.0.0.1:{http.server_port}")
            user.PostMessageW(address, 0x0100, 13, 1)  # Enter via the dialog keyboard loop
            wait(lambda: "503" in text(status))
            assert user.IsWindowEnabled(action) and "连接管理台" in text(action)
            capture(window, "connection-error")
            set_address("127.0.0.1:18882")
            assert text(status) == "等待连接"
        select(2)
        assert not (user.GetWindowLongW(address, -16) & 0x10000000)
        assert user.GetNextDlgTabItem(window,combo,False) == action
        assert "SSH" in text(action)
        user.PostMessageW(window,0x0111,1006,0)
        ssh=wait(lambda: dialog_with(2003))
        assert text(user.GetDlgItem(ssh,2004)) == "18882"
        capture(ssh, "ssh")
        user.PostMessageW(ssh,0x0111,2,0)
        wait(lambda: not dialog_with(2003))
        if realm:
            open_workbench(binary, realm, window, combo, process, user, text)
        user.PostMessageW(window,0x0010,0,0)
        assert process.wait(8) == 0
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(5)
        if previous_dpi:
            user.SetThreadDpiAwarenessContext(previous_dpi)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--realm", help="Optional running Rust manager URL")
    parser.add_argument("--screenshots", type=Path, help="Save the rendered native dialogs for inspection")
    args = parser.parse_args()
    binary = args.binary.resolve()
    for invalid in ("http://example.invalid:18882", "https://user@example.invalid", "file:///c:/",
                    "http://127.0.0.1:72000", "http://127.0.0.1/admin/?data=1", "https://example.invalid/not-admin"):
        probe(binary, invalid, 2)
    with server() as http:
        url=f"http://127.0.0.1:{http.server_port}"
        probe(binary,url,0)
        http.mime="text/html"
        probe(binary,url,3)
        http.mime="application/json"
        http.status=302
        probe(binary,url,3)
    with TemporaryDirectory(prefix="manager-tls-") as tmp:
        cert,key=Path(tmp)/"cert.pem",Path(tmp)/"key.pem"
        config = Path(tmp)/"openssl.cnf"
        config.write_text("[req]\ndistinguished_name=dn\n[dn]\n", encoding="ascii")
        subprocess.run(["openssl","req","-config",config,"-x509","-newkey","rsa:2048","-nodes","-subj","/CN=127.0.0.1",
                        "-addext","subjectAltName=IP:127.0.0.1","-days","1","-keyout",key,"-out",cert],
                       check=True,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
        tls=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert,key)
        with server(tls) as http:
            assert "证书" in probe(binary,f"https://127.0.0.1:{http.server_port}",3)
    if args.realm:
        probe(binary,args.realm,0)
    native_dialogs(binary, args.realm, args.screenshots)
    print("PASS manager EXE address policy, JSON session probe, redirect and untrusted TLS rejection, three native connection modes")


if __name__ == "__main__":
    main()
