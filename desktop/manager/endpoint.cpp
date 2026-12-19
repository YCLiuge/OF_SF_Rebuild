#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <winhttp.h>
#include <algorithm>
#include <cwctype>
#include <string>
#include "endpoint.hpp"

namespace {
struct HttpHandle {
    HINTERNET handle;
    ~HttpHandle() { if (handle) WinHttpCloseHandle(handle); }
};

bool loopbackHost(const std::wstring& host) {
    if (_wcsicmp(host.c_str(), L"localhost") == 0) return true;
    IN_ADDR ipv4{};
    if (InetPtonW(AF_INET, host.c_str(), &ipv4) == 1)
        return ipv4.S_un.S_un_b.s_b1 == 127;
    IN6_ADDR ipv6{};
    return InetPtonW(AF_INET6, host.c_str(), &ipv6) == 1 && IN6_IS_ADDR_LOOPBACK(&ipv6);
}

bool probeError(DWORD code, std::wstring& error) {
    switch (code) {
    case ERROR_WINHTTP_SECURE_FAILURE:
        error = L"HTTPS 证书未通过 Windows 验证。请检查域名、证书链和系统时间。";
        break;
    case ERROR_WINHTTP_NAME_NOT_RESOLVED:
        error = L"无法解析服务器域名。请检查地址或 DNS。";
        break;
    case ERROR_WINHTTP_CANNOT_CONNECT:
        error = L"管理端口无法连接。请核对地址和端口，并确认服务器或转发已启动。";
        break;
    case ERROR_WINHTTP_CONNECTION_ERROR:
        error = L"连接被远端中断。请重试，或请服主检查管理隧道与 HTTPS 监听。";
        break;
    case ERROR_WINHTTP_TIMEOUT:
        error = L"管理服务连接超时。请检查网络和服务状态。";
        break;
    default:
        error = L"连接管理服务失败，Windows 错误 " + std::to_wstring(code) + L"。";
        break;
    }
    return false;
}
} // namespace

bool ParseManagerEndpoint(std::wstring address, bool defaultSecure, ManagerEndpoint& out, std::wstring& error) {
    auto first = address.find_first_not_of(L" \r\n\t");
    if (first != std::wstring::npos)
        address = address.substr(first, address.find_last_not_of(L" \r\n\t") - first + 1);
    error = L"请输入域名或 IP，可附端口。地址须指向 /admin/，请勿填写账号、密码或查询参数。";
    if (first == std::wstring::npos || address.size() > 2048 ||
        address.find_first_of(L"@?#%\\\"") != std::wstring::npos ||
        std::any_of(address.begin(), address.end(), [](wchar_t c) { return std::iswspace(c) || c < 32; }))
        return false;
    if (address.find(L"://") == std::wstring::npos)
        address = (defaultSecure ? L"https://" : L"http://") + address;

    URL_COMPONENTS parts{};
    parts.dwStructSize = sizeof(parts);
    parts.dwHostNameLength = parts.dwUrlPathLength = parts.dwExtraInfoLength = static_cast<DWORD>(-1);
    if (!WinHttpCrackUrl(address.c_str(), 0, 0, &parts) || !parts.dwHostNameLength ||
        (parts.nScheme != INTERNET_SCHEME_HTTP && parts.nScheme != INTERNET_SCHEME_HTTPS) ||
        parts.dwExtraInfoLength || !parts.nPort) return false;
    const auto authorityStart = address.find(L"://") + 3;
    const auto authority = address.substr(authorityStart, address.find(L'/', authorityStart) - authorityStart);
    const auto separator = authority.find_last_of(L':');
    const auto bracket = authority.find_last_of(L']');
    if (separator != std::wstring::npos && (bracket == std::wstring::npos || separator > bracket)) {
        const auto port = authority.substr(separator + 1);
        if (port.empty() || port.size() > 5 || port.find_first_not_of(L"0123456789") != std::wstring::npos ||
            std::stoul(port) != parts.nPort) return false;
    }
    const std::wstring path(parts.dwUrlPathLength ? parts.lpszUrlPath : L"", parts.dwUrlPathLength);
    if (!path.empty() && path != L"/" && path != L"/admin" && path != L"/admin/" && path != L"/admin/index.html")
        return false;
    std::wstring host(parts.lpszHostName, parts.dwHostNameLength);
    if (host.size() >= 2 && host.front() == L'[' && host.back() == L']') host = host.substr(1, host.size()-2);
    bool ipv6 = host.find(L':') != std::wstring::npos;
    IN6_ADDR ip{};
    if (ipv6 && InetPtonW(AF_INET6, host.c_str(), &ip) != 1) return false;
    bool secure = parts.nScheme == INTERNET_SCHEME_HTTPS;
    const bool local = loopbackHost(host);
    if (!secure && !local) {
        error = L"远程管理请使用 HTTPS，或通过 SSH 转发至本机回环地址。";
        return false;
    }
    // Rebuild from parsed fields so the same authority is probed and opened in Edge.
    std::wstring origin = secure ? L"https://" : L"http://";
    origin += ipv6 ? L"[" + host + L"]" : host;
    if (parts.nPort != (secure ? 443 : 80)) origin += L":" + std::to_wstring(parts.nPort);
    out = {origin + L"/admin/", host, parts.nPort, secure, local};
    error.clear();
    return true;
}

bool ProbeManagerEndpoint(const ManagerEndpoint& endpoint, std::wstring& error) {
    HttpHandle session{WinHttpOpen(L"OF_SF_Manager/1.1",
        endpoint.loopback ? WINHTTP_ACCESS_TYPE_NO_PROXY : WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0)};
    if (!session.handle) return probeError(GetLastError(), error);
    WinHttpSetTimeouts(session.handle, 3500, 3500, 5000, 5000);
    HttpHandle connection{WinHttpConnect(session.handle, endpoint.host.c_str(), endpoint.port, 0)};
    if (!connection.handle) return probeError(GetLastError(), error);
    HttpHandle request{WinHttpOpenRequest(connection.handle, L"GET", L"/admin/v1/auth/session", nullptr,
        WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES, endpoint.secure ? WINHTTP_FLAG_SECURE : 0)};
    if (!request.handle) return probeError(GetLastError(), error);
    DWORD disabled = WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
    if (!WinHttpSetOption(request.handle, WINHTTP_OPTION_DISABLE_FEATURE, &disabled, sizeof(disabled)) ||
        !WinHttpSendRequest(request.handle, WINHTTP_NO_ADDITIONAL_HEADERS, 0, WINHTTP_NO_REQUEST_DATA, 0, 0, 0) ||
        !WinHttpReceiveResponse(request.handle, nullptr)) return probeError(GetLastError(), error);
    DWORD status{}, size = sizeof(status);
    if (!WinHttpQueryHeaders(request.handle, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_HEADER_NAME_BY_INDEX, &status, &size, WINHTTP_NO_HEADER_INDEX)) return probeError(GetLastError(), error);
    wchar_t type[256]{};
    size = sizeof(type);
    bool json = WinHttpQueryHeaders(request.handle, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_HEADER_NAME_BY_INDEX,
        type, &size, WINHTTP_NO_HEADER_INDEX) && _wcsnicmp(type, L"application/json", 16) == 0;
    if ((status != 200 && status != 401) || !json) {
        error = L"该地址未返回区服管理会话接口，HTTP " + std::to_wstring(status) + L"。请检查是否误用了游戏端口。";
        return false;
    }
    return true;
}
