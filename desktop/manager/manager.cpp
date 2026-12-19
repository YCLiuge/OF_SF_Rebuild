#include <winsock2.h>
#include <windows.h>
#include <commctrl.h>
#include <shlobj.h>
#include <shellapi.h>
#include <filesystem>
#include <future>
#include <string>
#include <vector>

#include "endpoint.hpp"
#include "connection_view.hpp"
#include "resource.h"
#include "ssh_transport.hpp"

namespace {
enum Mode { Local, RemoteHttps, Ssh };
const wchar_t* prefs = L"Software\\OverField\\RealmManager";
constexpr UINT probeComplete = WM_APP + 1;

std::wstring readPref(const wchar_t* name) {
    wchar_t buf[2049]{};
    DWORD size = sizeof(buf);
    if (RegGetValueW(HKEY_CURRENT_USER, prefs, name, RRF_RT_REG_SZ, nullptr, buf, &size) == ERROR_SUCCESS)
        return buf;
    return {};
}

void savePref(const wchar_t* name, const std::wstring& value) {
    RegSetKeyValueW(HKEY_CURRENT_USER, prefs, name, REG_SZ, value.c_str(),
                    static_cast<DWORD>((value.size()+1) * sizeof(wchar_t)));
}

std::wstring quote(const std::wstring& arg) {
    std::wstring result = L"\"";
    size_t backslashes = 0;
    for (wchar_t c : arg) {
        if (c == L'\\') { ++backslashes; continue; }
        result.append(c == L'"' ? backslashes * 2 + 1 : backslashes, L'\\');
        result += c;
        backslashes = 0;
    }
    result.append(backslashes * 2, L'\\');
    return result + L"\"";
}

std::filesystem::path browserPath() {
    for (const auto* exe : {L"msedge.exe", L"chrome.exe"}) {
        const auto key = std::wstring(L"Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\") + exe;
        for (auto hive : {HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER}) {
            wchar_t path[32768]{};
            DWORD size = sizeof(path);
            if (RegGetValueW(hive, key.c_str(), nullptr, RRF_RT_REG_SZ, nullptr, path, &size) == ERROR_SUCCESS) {
                std::error_code ec;
                if (std::filesystem::is_regular_file(path, ec)) return path;
            }
        }
    }
    for (const auto* var : {L"ProgramFiles(x86)", L"ProgramFiles", L"LOCALAPPDATA"}) {
        wchar_t base[32768]{};
        if (!GetEnvironmentVariableW(var, base, ARRAYSIZE(base))) continue;
        for (const auto* leaf : {L"Microsoft\\Edge\\Application\\msedge.exe", L"Google\\Chrome\\Application\\chrome.exe"}) {
            auto path = std::filesystem::path(base) / leaf;
            std::error_code ec;
            if (std::filesystem::is_regular_file(path, ec)) return path;
        }
    }
    return {};
}

std::filesystem::path profileDirectory(const std::wstring& key) {
    PWSTR local = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_LocalAppData, KF_FLAG_DEFAULT, nullptr, &local))) return {};
    auto base = std::filesystem::path(local);
    CoTaskMemFree(local);
    // Cookies ignore port numbers. Isolate each realm even when several SSH forwards share localhost.
    uint64_t hash = 14695981039346656037ull;
    for (wchar_t c : key) { hash ^= static_cast<uint16_t>(c); hash *= 1099511628211ull; }
    wchar_t id[17]{};
    swprintf_s(id, L"%016llx", static_cast<unsigned long long>(hash));
    auto profile = base / L"OverField" / L"RealmManager" / L"Profiles" / id;
    std::error_code ec;
    std::filesystem::create_directories(profile, ec);
    return ec ? std::filesystem::path{} : profile;
}

bool openWorkbench(HWND owner, const std::wstring& url, const std::wstring& key, std::wstring& message) {
    const auto browser = browserPath();
    if (browser.empty()) {
        if (reinterpret_cast<INT_PTR>(ShellExecuteW(owner,L"open",url.c_str(),nullptr,nullptr,SW_SHOWNORMAL)) <= 32) {
            message = L"未找到系统浏览器。请安装 Microsoft Edge，或选择默认浏览器后重试。";
            return false;
        }
        message = L"已在默认浏览器打开管理台。";
        return true;
    }
    const auto profile = profileDirectory(key);
    if (profile.empty()) {
        message = L"无法创建管理浏览器配置目录，请检查本地账户的写入权限。";
        return false;
    }
    auto cmd = quote(browser.wstring()) + L" --no-first-run --no-default-browser-check "
             + quote(L"--user-data-dir=" + profile.wstring()) + L" " + quote(L"--app=" + url);
    STARTUPINFOW start{sizeof(start)};
    PROCESS_INFORMATION process{};
    if (!CreateProcessW(browser.c_str(), cmd.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &start, &process)) {
        message = L"未能打开管理窗口，Windows 错误 " + std::to_wstring(GetLastError()) + L"。";
        return false;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    message = L"已打开区服管理台。";
    return true;
}

struct DialogState {
    ConnectionView view;
    Mode mode = RemoteHttps;
    std::wstring addresses[2] = {L"127.0.0.1:18882", L""};
    std::future<std::wstring> probe;
    ManagerEndpoint target;
    std::wstring profileKey;
};

const wchar_t* actionText(Mode mode) {
    return mode == Ssh ? L"设置 SSH 连接(&C)" : L"连接管理台(&C)";
}

LRESULT CALLBACK addressKeys(HWND edit, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR, DWORD_PTR) {
    if (msg == WM_KEYDOWN && wp == 'A' && (GetKeyState(VK_CONTROL) & 0x8000)) {
        SendMessageW(edit, EM_SETSEL, 0, -1);
        return 0;
    }
    if (msg == WM_CHAR && wp == 1) return 0;
    return DefSubclassProc(edit, msg, wp, lp);
}

void chooseMode(HWND window, DialogState& state, Mode mode) {
    state.mode = mode;
    const bool ssh = mode == Ssh;
    SetDlgItemTextW(window, ID_ADDRESS_LABEL, ssh ? L"隧道设置" : L"管理地址(&A)");
    ShowWindow(GetDlgItem(window, ID_ADDRESS), ssh ? SW_HIDE : SW_SHOW);
    ShowWindow(GetDlgItem(window, ID_SSH_DETAIL), ssh ? SW_SHOW : SW_HIDE);
    if (!ssh) {
        SetDlgItemTextW(window, ID_ADDRESS, state.addresses[mode].c_str());
        SendDlgItemMessageW(window, ID_ADDRESS, EM_SETCUEBANNER, TRUE,
            reinterpret_cast<LPARAM>(mode == Local ? L"127.0.0.1:18882" : L"https://manage.example.com:18443"));
    }
    SetDlgItemTextW(window, ID_HINT, ssh ? L"下一步填写 SSH 登录信息。隧道运行期间请保持本窗口开启。"
        : mode == RemoteHttps ? L"可粘贴完整管理链接，或输入与 HTTPS 证书匹配的域名或 IP 和端口。"
                              : L"输入本机管理服务或已有 SSH 转发所监听的回环地址和端口。");
    SetDlgItemTextW(window, ID_CONNECT, actionText(mode));
    state.view.status(window, ConnectionStatus::Ready, L"等待连接");
}

void setBusy(HWND window, bool busy) {
    for (int id : {ID_CONNECT, ID_MODE, ID_ADDRESS}) EnableWindow(GetDlgItem(window, id), !busy);
}

void connect(HWND window, DialogState& state) {
    if (state.probe.valid()) return;
    std::wstring raw, error;
    if (state.mode == Ssh) {
        if (!OpenSshTunnel(window, raw, error)) {
            state.view.status(window, error.empty() ? ConnectionStatus::Ready : ConnectionStatus::Failed,
                              error.empty() ? L"等待连接" : error);
            return;
        }
    } else {
        wchar_t input[2049]{};
        GetDlgItemTextW(window, ID_ADDRESS, input, ARRAYSIZE(input));
        raw = input;
    }
    if (!ParseManagerEndpoint(raw, state.mode == RemoteHttps, state.target, error)) {
        if (state.mode == Ssh) CloseSshTunnel(raw);
        state.view.status(window, ConnectionStatus::Failed, error);
        if (state.mode != Ssh) SetFocus(GetDlgItem(window, ID_ADDRESS));
        return;
    }
    if ((state.mode != RemoteHttps && !state.target.loopback) || (state.mode == RemoteHttps && !state.target.secure)) {
        if (state.mode == Ssh) CloseSshTunnel(raw);
        state.view.status(window, ConnectionStatus::Failed, state.mode == RemoteHttps ?
            L"请使用 HTTPS 管理地址，或选择本机转发连接。" : L"请输入本机回环地址或选择远程 HTTPS。");
        if (state.mode != Ssh) SetFocus(GetDlgItem(window, ID_ADDRESS));
        return;
    }
    state.profileKey = state.mode == Ssh ? L"ssh:" + SshProfileKey() : state.target.url;
    try {
        state.probe = std::async(std::launch::async, [window, endpoint = state.target]() {
            std::wstring failure;
            ProbeManagerEndpoint(endpoint, failure);
            PostMessageW(window, probeComplete, 0, 0);
            return failure;
        });
        setBusy(window, true);
        SetDlgItemTextW(window, ID_CONNECT, L"正在连接…");
        state.view.status(window, ConnectionStatus::Checking, L"正在检查 " + state.target.url);
        return;
    } catch (const std::system_error&) {
        if (state.mode == Ssh) CloseSshTunnel(raw);
        state.view.status(window, ConnectionStatus::Failed, L"无法启动网络检查，请重试。");
    }
}

INT_PTR CALLBACK mainDialog(HWND window, UINT msg, WPARAM wp, LPARAM lp) {
    auto* state = reinterpret_cast<DialogState*>(GetWindowLongPtrW(window, DWLP_USER));
    if (msg == WM_INITDIALOG) {
        state = reinterpret_cast<DialogState*>(lp);
        SetWindowLongPtrW(window, DWLP_USER, lp);
        for (auto* title : {L"本机或已有转发", L"远程 HTTPS", L"SSH 安全连接"})
            SendDlgItemMessageW(window, ID_MODE, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(title));
        for (int i=0; i<2; ++i) {
            auto saved = readPref(i == Local ? L"LocalEndpoint" : L"HttpsEndpoint");
            if (!saved.empty()) state->addresses[i] = saved;
        }
        const auto saved = readPref(L"Mode");
        if (saved == L"local") state->mode = Local;
        else if (saved == L"ssh") state->mode = Ssh;
        SendDlgItemMessageW(window, ID_MODE, CB_SETCURSEL, state->mode, 0);
        SendDlgItemMessageW(window, ID_ADDRESS, EM_SETLIMITTEXT, 2048, 0);
        SetWindowSubclass(GetDlgItem(window, ID_ADDRESS), addressKeys, 1, 0);
        auto icon = LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(ID_ICON));
        SendMessageW(window, WM_SETICON, ICON_BIG, reinterpret_cast<LPARAM>(icon));
        SendMessageW(window, WM_SETICON, ICON_SMALL, reinterpret_cast<LPARAM>(icon));
        chooseMode(window, *state, state->mode);
        state->view.refresh(window);
        SetFocus(GetDlgItem(window, state->mode == Ssh ? ID_MODE : ID_ADDRESS));
        return FALSE;
    }
    if (!state) return FALSE;
    INT_PTR result;
    if (state->view.handle(window, msg, wp, lp, result)) return result;
    if (msg == WM_COMMAND) {
        const int id = LOWORD(wp);
        if (id == ID_ADDRESS && HIWORD(wp) == EN_CHANGE) {
            state->view.inputChanged(window);
            return TRUE;
        }
        if (id == ID_MODE && HIWORD(wp) == CBN_SELCHANGE) {
            if (state->mode != Ssh) {
                wchar_t input[2049]{};
                GetDlgItemTextW(window,ID_ADDRESS,input,ARRAYSIZE(input));
                state->addresses[state->mode] = input;
            }
            chooseMode(window, *state, static_cast<Mode>(SendDlgItemMessageW(window,ID_MODE,CB_GETCURSEL,0,0)));
            return TRUE;
        }
        if (id == ID_CONNECT || id == IDOK) { connect(window, *state); return TRUE; }
        if (id == IDCANCEL) { EndDialog(window, 0); return TRUE; }
    } else if (msg == probeComplete && state->probe.valid()) {
        setBusy(window, false);
        SetDlgItemTextW(window, ID_CONNECT, actionText(state->mode));
        auto status = state->probe.get();
        const bool opened = status.empty() && openWorkbench(window, state->target.url, state->profileKey, status);
        if (opened) {
            savePref(L"Mode", state->mode == Ssh ? L"ssh" : state->mode == Local ? L"local" : L"https");
            if (state->mode != Ssh) savePref(state->mode == Local ? L"LocalEndpoint" : L"HttpsEndpoint", state->target.url);
        } else if (state->mode == Ssh) {
            CloseSshTunnel(state->target.url);
        }
        state->view.status(window, opened ? ConnectionStatus::Connected : ConnectionStatus::Failed, status);
        if (!opened && state->mode != Ssh && GetActiveWindow() == window)
            SetFocus(GetDlgItem(window, ID_ADDRESS));
        return TRUE;
    } else if (msg == WM_CLOSE) { EndDialog(window, 0); return TRUE; }
    return FALSE;
}
} // namespace

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int) {
    WSADATA data{};
    if (WSAStartup(MAKEWORD(2,2), &data) != 0) return 1;
    INITCOMMONCONTROLSEX controls{sizeof(controls), ICC_STANDARD_CLASSES};
    InitCommonControlsEx(&controls);
    int count{};
    auto argv = CommandLineToArgvW(GetCommandLineW(), &count);
    int result = 0;
    if (argv && count == 3 && std::wstring(argv[1]) == L"--probe") {
        ManagerEndpoint endpoint;
        std::wstring error;
        if (!ParseManagerEndpoint(argv[2], true, endpoint, error)) result = 2;
        else if (!ProbeManagerEndpoint(endpoint, error)) result = 3;
        const auto message = result ? error + L"\r\n" : L"OK\r\n";
        const auto output = GetStdHandle(result ? STD_ERROR_HANDLE : STD_OUTPUT_HANDLE);
        if (output && output != INVALID_HANDLE_VALUE) {
            DWORD written{};
            if (!WriteConsoleW(output, message.c_str(), static_cast<DWORD>(message.size()), &written, nullptr)) {
                auto length = WideCharToMultiByte(CP_UTF8, 0, message.c_str(), -1, nullptr, 0, nullptr, nullptr);
                std::string bytes(length, '\0');
                WideCharToMultiByte(CP_UTF8, 0, message.c_str(), -1, bytes.data(), length, nullptr, nullptr);
                WriteFile(output, bytes.data(), static_cast<DWORD>(bytes.size()-1), &written, nullptr);
            }
        }
    } else if (count == 1) {
        DialogState state;
        if (DialogBoxParamW(instance, MAKEINTRESOURCEW(ID_MANAGER), nullptr, mainDialog,
                            reinterpret_cast<LPARAM>(&state)) == -1) result = 1;
    } else result = 2;
    if (argv) LocalFree(argv);
    WSACleanup();
    return result;
}
