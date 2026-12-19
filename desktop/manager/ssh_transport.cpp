#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <iphlpapi.h>
#include <algorithm>
#include <cctype>
#include <cwctype>
#include <iterator>
#include <memory>
#include <string>
#include <vector>
#include "ssh_transport.hpp"
#include "connection_view.hpp"

namespace {
constexpr int Dialog = 201, Host = 2001, User = 2002, SshPort = 2003, AdminPort = 2004;
constexpr UINT_PTR PollTimer = 1;

struct Tunnel {
    HANDLE job = nullptr, process = nullptr;
    DWORD pid = 0;
    unsigned short port = 0;
    std::wstring url() const { return L"http://127.0.0.1:" + std::to_wstring(port) + L"/admin/"; }
    ~Tunnel() {
        if (job) CloseHandle(job);
        if (process) CloseHandle(process);
    }
};

// Each connected profile retains its own job until the application exits.
std::vector<std::unique_ptr<Tunnel>> sessions;
std::wstring lastProfile;

std::wstring field(HWND dlg, int id) {
    auto input = GetDlgItem(dlg, id);
    std::wstring text(GetWindowTextLengthW(input) + 1, L'\0');
    text.resize(GetWindowTextW(input, text.data(), static_cast<int>(text.size())));
    auto first = text.find_first_not_of(L" \t");
    if (first == std::wstring::npos) return {};
    return text.substr(first, text.find_last_not_of(L" \t") - first + 1);
}

unsigned short portNumber(const std::wstring& text) {
    if (text.empty() || text.size() > 5 || text.find_first_not_of(L"0123456789") != std::wstring::npos) return 0;
    auto n = std::stoul(text);
    return n <= 65535 ? static_cast<unsigned short>(n) : 0;
}

std::wstring sshPath() {
    wchar_t buffer[32768];
    const auto available = [](const std::wstring& path) {
        auto attrs = GetFileAttributesW(path.c_str());
        return attrs != INVALID_FILE_ATTRIBUTES && !(attrs & FILE_ATTRIBUTE_DIRECTORY);
    };
    auto n = GetSystemDirectoryW(buffer, static_cast<UINT>(std::size(buffer)));
    if (n && n < std::size(buffer)) {
        const auto path = std::wstring(buffer) + L"\\OpenSSH\\ssh.exe";
        if (available(path)) return path;
    }
    for (auto variable : {L"ProgramW6432", L"ProgramFiles"}) {
        n = GetEnvironmentVariableW(variable, buffer, static_cast<DWORD>(std::size(buffer)));
        if (!n || n >= std::size(buffer)) continue;
        const auto path = std::wstring(buffer) + L"\\OpenSSH\\ssh.exe";
        if (available(path)) return path;
    }
    return {};
}

// CreateProcessW takes one command line. Escape quotes and their preceding
// backslashes according to the Windows argv rules, including trailing slashes.
std::wstring quote(const std::wstring& value) {
    std::wstring result(1, L'"');
    size_t slashes = 0;
    for (auto c : value) {
        if (c == L'\\') { ++slashes; continue; }
        result.append(c == L'"' ? slashes * 2 + 1 : slashes, L'\\');
        result += c;
        slashes = 0;
    }
    result.append(slashes * 2, L'\\');
    return result + L'"';
}

sockaddr_in localAddress(unsigned short port) {
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(port);
    return addr;
}

unsigned short allocatePort() {
    SOCKET s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (s == INVALID_SOCKET) return 0;
    auto addr = localAddress(0);
    int len = sizeof(addr);
    BOOL exclusive = TRUE;
    const bool ok = setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, reinterpret_cast<const char*>(&exclusive), sizeof(exclusive)) == 0 &&
        bind(s, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == 0 &&
        getsockname(s, reinterpret_cast<sockaddr*>(&addr), &len) == 0;
    closesocket(s);
    return ok ? ntohs(addr.sin_port) : 0;
}

bool ownsListener(const Tunnel& tunnel) {
    ULONG bytes = 0;
    if (GetExtendedTcpTable(nullptr, &bytes, FALSE, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0) != ERROR_INSUFFICIENT_BUFFER) return false;
    std::vector<unsigned char> storage(bytes);
    auto table = reinterpret_cast<PMIB_TCPTABLE_OWNER_PID>(storage.data());
    if (GetExtendedTcpTable(table, &bytes, FALSE, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0) != NO_ERROR) return false;
    for (DWORD i = 0; i < table->dwNumEntries; ++i) {
        const auto& r = table->table[i];
        if (r.dwOwningPid == tunnel.pid && r.dwLocalAddr == htonl(INADDR_LOOPBACK) &&
            ntohs(static_cast<unsigned short>(r.dwLocalPort)) == tunnel.port) return true;
    }
    return false;
}

std::unique_ptr<Tunnel> start(const std::wstring& host, const std::wstring& user,
                              unsigned short sshPort, unsigned short adminPort, std::wstring& error) {
    auto exe = sshPath();
    if (exe.empty()) { error = L"未找到 Windows OpenSSH 客户端。请安装 OpenSSH Client 后重试。"; return {}; }
    auto t = std::make_unique<Tunnel>();
    t->port = allocatePort();
    if (!t->port) { error = L"系统未能分配本地回环端口。"; return {}; }
    const auto forward = L"127.0.0.1:" + std::to_wstring(t->port) + L":127.0.0.1:" + std::to_wstring(adminPort);
    // This manager connects to the entered host directly. Its sole forward is
    // independent of any LocalForward/RemoteForward or shell hooks in user config.
    auto command = quote(exe) + L" -F none -N -T -o ExitOnForwardFailure=yes -o GatewayPorts=no"
        L" -o StrictHostKeyChecking=ask -o ConnectTimeout=20"
        L" -o ServerAliveInterval=30 -o ServerAliveCountMax=3 -L " + quote(forward) +
        L" -p " + std::to_wstring(sshPort) + L" -l " + quote(user) + L" -- " + quote(host);
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    t->job = CreateJobObjectW(nullptr, nullptr);
    if (!t->job || !SetInformationJobObject(t->job, JobObjectExtendedLimitInformation, &limits, sizeof(limits))) {
        error = L"无法创建 SSH 进程作业，Windows 错误 " + std::to_wstring(GetLastError());
        return {};
    }
    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};
    wchar_t title[] = L"OpenSSH · OF_SF 区服管理";
    si.lpTitle = title;
    if (!CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, FALSE,
                        CREATE_NEW_CONSOLE | CREATE_SUSPENDED, nullptr, nullptr, &si, &pi)) {
        error = L"无法启动 Windows OpenSSH，错误 " + std::to_wstring(GetLastError());
        return {};
    }
    t->process = pi.hProcess;
    t->pid = pi.dwProcessId;
    const bool started = AssignProcessToJobObject(t->job, pi.hProcess) && ResumeThread(pi.hThread) != static_cast<DWORD>(-1);
    if (!started) {
        error = L"无法托管 SSH 进程，Windows 错误 " + std::to_wstring(GetLastError());
        TerminateProcess(pi.hProcess, 1);
    }
    CloseHandle(pi.hThread);
    if (!started) return {};
    return t;
}

enum class Readiness { Pending, Ready, Failed };

// Timer-driven nonblocking HTTP prevents a blackholed remote port from
// freezing Cancel. No worker thread can outlive the modal dialog.
struct AdminProbe {
    SOCKET s = INVALID_SOCKET;
    std::string request, response;
    size_t sent = 0;
    ULONGLONG began = GetTickCount64();
    explicit AdminProbe(unsigned short port) {
        s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
        if (s == INVALID_SOCKET) return;
        u_long yes = 1;
        auto addr = localAddress(port);
        if (ioctlsocket(s, FIONBIO, &yes) == SOCKET_ERROR ||
            (connect(s, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == SOCKET_ERROR && WSAGetLastError() != WSAEWOULDBLOCK)) {
            closesocket(s);
            s = INVALID_SOCKET;
        }
        request = "GET /admin/ HTTP/1.0\r\nHost: 127.0.0.1:" + std::to_string(port) +
                  "\r\nAccept: text/html\r\nConnection: close\r\n\r\n";
    }
    ~AdminProbe() { if (s != INVALID_SOCKET) closesocket(s); }

    Readiness poll() {
        if (s == INVALID_SOCKET || GetTickCount64() - began > 7000) return Readiness::Failed;
        if (sent < request.size()) {
            fd_set writeSet, errors;
            FD_ZERO(&writeSet); FD_SET(s, &writeSet);
            FD_ZERO(&errors); FD_SET(s, &errors);
            timeval timeout{};
            int n = select(0, nullptr, &writeSet, &errors, &timeout);
            if (n == SOCKET_ERROR || FD_ISSET(s, &errors)) return Readiness::Failed;
            if (!n) return Readiness::Pending;
            int count = send(s, request.data() + sent, static_cast<int>(request.size() - sent), 0);
            if (count == SOCKET_ERROR) return WSAGetLastError() == WSAEWOULDBLOCK ? Readiness::Pending : Readiness::Failed;
            sent += count;
            if (sent < request.size()) return Readiness::Pending;
        }
        char block[8192];
        int count = recv(s, block, sizeof(block), 0);
        if (count == SOCKET_ERROR) return WSAGetLastError() == WSAEWOULDBLOCK ? Readiness::Pending : Readiness::Failed;
        if (count == 0) return Readiness::Failed;
        response.append(block, count);
        auto end = response.find("\r\n\r\n");
        if (end != std::string::npos) {
            auto headers = response.substr(0, end + 2);
            std::transform(headers.begin(), headers.end(), headers.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
            if ((headers.compare(0, 13, "http/1.1 200 ") != 0 && headers.compare(0, 13, "http/1.0 200 ") != 0) ||
                headers.find("\r\ncontent-type: text/html") == std::string::npos) return Readiness::Failed;
            if (response.find("<title>OF_SF_Manager", end + 4) != std::string::npos) return Readiness::Ready;
        }
        return response.size() > 65536 ? Readiness::Failed : Readiness::Pending;
    }
};

struct DialogState {
    ConnectionView view;
    std::unique_ptr<Tunnel> tunnel;
    std::unique_ptr<AdminProbe> probe;
    std::wstring url, profile;
    ULONGLONG started = 0;
};

void enableInputs(HWND dlg, bool enable) {
    for (int id : {Host, User, SshPort, AdminPort, IDOK}) EnableWindow(GetDlgItem(dlg, id), enable);
}

void fail(HWND dlg, DialogState& st, const std::wstring& error) {
    KillTimer(dlg, PollTimer);
    st.probe.reset();
    st.tunnel.reset();
    enableInputs(dlg, true);
    st.view.status(dlg, ConnectionStatus::Failed, error);
    SetFocus(GetDlgItem(dlg, Host));
}

void connectDialog(HWND dlg, DialogState& st) {
    auto host = field(dlg, Host), user = field(dlg, User);
    auto sshPort = portNumber(field(dlg, SshPort)), adminPort = portNumber(field(dlg, AdminPort));
    if (host.size() > 2 && host.front() == L'[' && host.back() == L']') host = host.substr(1, host.size() - 2);
    if (host.empty() || host.front() == L'-' ||
        host.find_first_not_of(L"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.:%-_") != std::wstring::npos ||
        user.empty() || std::any_of(user.begin(), user.end(), [](wchar_t c) { return c < 32; }) || !sshPort || !adminPort) {
        st.view.status(dlg, ConnectionStatus::Failed, L"请填写服务器域名或 IP、SSH 用户名，以及 1 至 65535 之间的端口。");
        return;
    }
    std::wstring error;
    st.tunnel = start(host, user, sshPort, adminPort, error);
    if (!st.tunnel) { fail(dlg, st, error); return; }
    std::transform(host.begin(), host.end(), host.begin(), [](wchar_t c) { return static_cast<wchar_t>(std::towlower(c)); });
    if (host.find(L':') != std::wstring::npos) host = L"[" + host + L"]";
    st.profile = user + L"@" + host + L":" + std::to_wstring(sshPort) + L"/" + std::to_wstring(adminPort);
    st.started = GetTickCount64();
    enableInputs(dlg, false);
    st.view.status(dlg, ConnectionStatus::Checking, L"正在连接。请在 OpenSSH 终端中按提示验证主机或输入 SSH 密码。");
    if (!SetTimer(dlg, PollTimer, 125, nullptr)) fail(dlg, st, L"无法启动 SSH 状态检测。");
}

void pollDialog(HWND dlg, DialogState& st) {
    if (!st.tunnel) return;
    auto& tunnel = *st.tunnel;
    if (WaitForSingleObject(tunnel.process, 0) != WAIT_TIMEOUT) {
        DWORD code = 0;
        GetExitCodeProcess(tunnel.process, &code);
        fail(dlg, st, L"OpenSSH 已退出（" + std::to_wstring(code) + L"）。请检查主机、登录方式与转发权限。");
        return;
    }
    if (GetTickCount64() - st.started > 180000) {
        fail(dlg, st, L"等待 SSH 登录超时。完成主机与凭据确认后可重新连接。");
        return;
    }
    if (!st.probe) {
        if (!ownsListener(tunnel)) return;
        st.view.status(dlg, ConnectionStatus::Checking, L"SSH 已建立，正在读取远端 /admin/ 管理页面。");
        st.probe = std::make_unique<AdminProbe>(tunnel.port);
    }
    const auto status = st.probe->poll();
    if (status == Readiness::Pending) return;
    if (status == Readiness::Failed || !ownsListener(tunnel)) {
        fail(dlg, st, L"SSH 已连接，但远端回环端口未返回 OF_SF 管理页。请检查管理端口与服务状态。");
        return;
    }
    KillTimer(dlg, PollTimer);
    st.probe.reset();
    st.url = tunnel.url();
    EndDialog(dlg, IDOK);
}

INT_PTR CALLBACK dialogProc(HWND dlg, UINT msg, WPARAM wp, LPARAM lp) {
    if (msg == WM_INITDIALOG) {
        SetWindowLongPtrW(dlg, DWLP_USER, lp);
        SetDlgItemTextW(dlg, SshPort, L"22");
        SetDlgItemTextW(dlg, AdminPort, L"18882");
        SendDlgItemMessageW(dlg, Host, EM_SETLIMITTEXT, 253, 0);
        SendDlgItemMessageW(dlg, User, EM_SETLIMITTEXT, 256, 0);
        for (int id : {SshPort, AdminPort}) SendDlgItemMessageW(dlg, id, EM_SETLIMITTEXT, 5, 0);
        auto& view = reinterpret_cast<DialogState*>(lp)->view;
        view.refresh(dlg);
        view.status(dlg, ConnectionStatus::Ready, L"等待连接");
        return TRUE;
    }
    auto* st = reinterpret_cast<DialogState*>(GetWindowLongPtrW(dlg, DWLP_USER));
    if (!st) return FALSE;
    INT_PTR result;
    if (st->view.handle(dlg, msg, wp, lp, result)) return result;
    if (msg == WM_COMMAND && HIWORD(wp) == EN_CHANGE) st->view.inputChanged(dlg);
    if (msg == WM_COMMAND && LOWORD(wp) == IDOK) {
        if (!st->tunnel) connectDialog(dlg, *st);
        return TRUE;
    }
    if (msg == WM_TIMER && wp == PollTimer) { pollDialog(dlg, *st); return TRUE; }
    if (msg == WM_CLOSE || (msg == WM_COMMAND && LOWORD(wp) == IDCANCEL)) {
        KillTimer(dlg, PollTimer);
        st->probe.reset();
        st->tunnel.reset();
        EndDialog(dlg, IDCANCEL);
        return TRUE;
    }
    return FALSE;
}
} // namespace

bool OpenSshTunnel(HWND owner, std::wstring& url, std::wstring& error) {
    url.clear();
    error.clear();
    sessions.erase(std::remove_if(sessions.begin(), sessions.end(), [](const auto& t) {
        return WaitForSingleObject(t->process, 0) == WAIT_OBJECT_0;
    }), sessions.end());
    WSADATA data{};
    if (WSAStartup(MAKEWORD(2, 2), &data)) { error = L"Windows 网络组件初始化失败。"; return false; }
    DialogState st;
    auto result = DialogBoxParamW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(Dialog), owner, dialogProc, reinterpret_cast<LPARAM>(&st));
    const auto code = GetLastError();
    st.probe.reset();
    WSACleanup();
    if (result != IDOK || !st.tunnel || st.url.empty()) {
        if (result == -1) error = L"无法加载 SSH 连接对话框，Windows 错误 " + std::to_wstring(code);
        return false;
    }
    url = st.url;
    lastProfile = st.profile;
    sessions.push_back(std::move(st.tunnel));
    return true;
}

std::wstring SshProfileKey() { return lastProfile; }

void CloseSshTunnel(const std::wstring& url) {
    sessions.erase(std::remove_if(sessions.begin(), sessions.end(), [&](const auto& t) {
        return t->url() == url;
    }), sessions.end());
}
