#pragma once
#include <string>

struct ManagerEndpoint {
    std::wstring url;
    std::wstring host;
    unsigned short port = 0;
    bool secure = false;
    bool loopback = false;
};

bool ParseManagerEndpoint(std::wstring address, bool defaultSecure, ManagerEndpoint& result, std::wstring& error);
bool ProbeManagerEndpoint(const ManagerEndpoint& endpoint, std::wstring& error);
