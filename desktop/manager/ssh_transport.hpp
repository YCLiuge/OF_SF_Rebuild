#pragma once

#include <windows.h>
#include <string>

bool OpenSshTunnel(HWND owner, std::wstring& url, std::wstring& error);
void CloseSshTunnel(const std::wstring& url);
std::wstring SshProfileKey();
