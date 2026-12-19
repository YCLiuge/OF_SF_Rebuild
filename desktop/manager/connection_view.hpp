#pragma once
#include <windows.h>
#include <commctrl.h>
#include <string>

enum class ConnectionStatus { Ready, Checking, Connected, Failed };

// Presentation belongs to the dialog and its monitor. The transport only supplies status text.
class ConnectionView {
    HFONT title_ = nullptr;
    HFONT label_ = nullptr;
    bool highContrast_ = false;
    ConnectionStatus status_ = ConnectionStatus::Ready;
    bool paint(HWND dialog) const;
    HBRUSH textColors(HWND item, HDC dc) const;
    bool drawAction(HWND dialog, const NMCUSTOMDRAW& draw) const;
public:
    ~ConnectionView();
    void refresh(HWND dialog);
    void status(HWND dialog, ConnectionStatus state, const std::wstring& text);
    void inputChanged(HWND dialog);
    bool handle(HWND dialog, UINT msg, WPARAM wp, LPARAM lp, INT_PTR& result);
};
