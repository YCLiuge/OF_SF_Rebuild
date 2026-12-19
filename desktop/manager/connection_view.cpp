#include "connection_view.hpp"
#include "resource.h"

namespace {
constexpr COLORREF pine = RGB(25, 53, 51), accent = RGB(14, 102, 91);
constexpr COLORREF body = RGB(255, 255, 255), footer = RGB(244, 247, 246);
constexpr COLORREF ink = RGB(25, 45, 43), muted = RGB(73, 94, 90);

void fill(HDC dc, RECT rect, COLORREF color) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &rect, static_cast<HBRUSH>(GetStockObject(DC_BRUSH)));
}

void setFont(HWND window, int id, HFONT font) {
    if (font) SendDlgItemMessageW(window, id, WM_SETFONT, reinterpret_cast<WPARAM>(font), TRUE);
}
}

ConnectionView::~ConnectionView() {
    if (title_) DeleteObject(title_);
    if (label_) DeleteObject(label_);
}

void ConnectionView::refresh(HWND dialog) {
    HIGHCONTRASTW hc{sizeof(hc)};
    highContrast_ = SystemParametersInfoW(SPI_GETHIGHCONTRAST, sizeof(hc), &hc, 0) &&
                    (hc.dwFlags & HCF_HIGHCONTRASTON);
    LOGFONTW font{};
    const auto base = reinterpret_cast<HFONT>(SendMessageW(dialog, WM_GETFONT, 0, 0));
    if (base && GetObjectW(base, sizeof(font), &font)) {
        font.lfWeight = FW_SEMIBOLD;
        auto label = CreateFontIndirectW(&font);
        font.lfHeight = -MulDiv(17, GetDpiForWindow(dialog), 72);
        auto title = CreateFontIndirectW(&font);
        if (label) {
            for (int id : {ID_ADDRESS_LABEL, ID_MODE_LABEL, ID_CONNECT, IDOK}) setFont(dialog, id, label);
            if (label_) DeleteObject(label_);
            label_ = label;
        }
        if (title) {
            setFont(dialog, ID_TITLE, title);
            if (title_) DeleteObject(title_);
            title_ = title;
        }
    }
    RedrawWindow(dialog, nullptr, nullptr, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

void ConnectionView::status(HWND dialog, ConnectionStatus state, const std::wstring& text) {
    status_ = state;
    const auto control = GetDlgItem(dialog, ID_STATUS) ? ID_STATUS : ID_SSH_STATUS;
    SetDlgItemTextW(dialog, control, text.c_str());
    NotifyWinEvent(EVENT_OBJECT_NAMECHANGE, GetDlgItem(dialog, control), OBJID_CLIENT, CHILDID_SELF);
}

void ConnectionView::inputChanged(HWND dialog) {
    if (status_ == ConnectionStatus::Failed || status_ == ConnectionStatus::Connected)
        status(dialog, ConnectionStatus::Ready, L"等待连接");
}

bool ConnectionView::paint(HWND dialog) const {
    if (highContrast_) return false;
    PAINTSTRUCT ps{};
    HDC dc = BeginPaint(dialog, &ps);
    RECT client{}, layout{0, 55, 0, 168};
    GetClientRect(dialog, &client);
    MapDialogRect(dialog, &layout);
    fill(dc, client, body);
    fill(dc, {0, 0, client.right, layout.top}, pine);
    fill(dc, {0, layout.bottom, client.right, client.bottom}, footer);
    fill(dc, {0, layout.bottom, client.right, layout.bottom + 1}, RGB(210, 222, 218));
    EndPaint(dialog, &ps);
    return true;
}

HBRUSH ConnectionView::textColors(HWND item, HDC dc) const {
    if (highContrast_) return nullptr;
    COLORREF background = body, foreground = ink;
    switch (GetDlgCtrlID(item)) {
    case ID_TITLE: background = pine; foreground = body; break;
    case ID_SUBTITLE: background = pine; foreground = RGB(194, 222, 215); break;
    case ID_HINT: foreground = muted; break;
    case ID_STATUS: case ID_SSH_STATUS:
        background = footer;
        foreground = status_ == ConnectionStatus::Failed ? RGB(159, 48, 38) :
                     status_ == ConnectionStatus::Connected ? accent : muted;
        break;
    case ID_MODE_LABEL: case ID_ADDRESS_LABEL: case ID_SSH_DETAIL: case -1: break;
    default: return nullptr;
    }
    SetTextColor(dc, foreground);
    SetBkColor(dc, background);
    SetDCBrushColor(dc, background);
    return static_cast<HBRUSH>(GetStockObject(DC_BRUSH));
}

bool ConnectionView::drawAction(HWND dialog, const NMCUSTOMDRAW& draw) const {
    if (highContrast_ || (draw.hdr.idFrom != ID_CONNECT && draw.hdr.idFrom != IDOK) ||
        draw.dwDrawStage != CDDS_PREPAINT) return false;
    const HDC dc = draw.hdc;
    const bool disabled = !IsWindowEnabled(draw.hdr.hwndFrom);
    const COLORREF button = disabled ? RGB(206, 219, 215) :
        (draw.uItemState & CDIS_SELECTED) ? pine : (draw.uItemState & CDIS_HOT) ? RGB(11, 83, 75) : accent;
    fill(dc, draw.rc, footer);
    const int saved = SaveDC(dc);
    SetDCBrushColor(dc, button);
    SetDCPenColor(dc, button);
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SelectObject(dc, GetStockObject(DC_PEN));
    const int radius = MulDiv(8, GetDpiForWindow(dialog), 96);
    RoundRect(dc, draw.rc.left, draw.rc.top, draw.rc.right, draw.rc.bottom, radius, radius);
    const auto font = reinterpret_cast<HFONT>(SendMessageW(draw.hdr.hwndFrom, WM_GETFONT, 0, 0));
    if (font) SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, disabled ? muted : body);
    wchar_t text[100]{};
    GetWindowTextW(draw.hdr.hwndFrom, text, ARRAYSIZE(text));
    RECT textRect = draw.rc;
    UINT flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    const auto ui = SendMessageW(dialog, WM_QUERYUISTATE, 0, 0);
    if (ui & UISF_HIDEACCEL) flags |= DT_HIDEPREFIX;
    DrawTextW(dc, text, -1, &textRect, flags);
    if ((draw.uItemState & CDIS_FOCUS) && !(ui & UISF_HIDEFOCUS)) {
        InflateRect(&textRect, -3, -3);
        DrawFocusRect(dc, &textRect);
    }
    RestoreDC(dc, saved);
    return true;
}

bool ConnectionView::handle(HWND dialog, UINT msg, WPARAM wp, LPARAM lp, INT_PTR& result) {
    constexpr UINT refreshDisplay = WM_APP + 2;
    result = FALSE;
    switch (msg) {
    case WM_CTLCOLORSTATIC:
        result = reinterpret_cast<INT_PTR>(textColors(reinterpret_cast<HWND>(lp), reinterpret_cast<HDC>(wp)));
        return result != FALSE;
    case WM_PAINT:
        result = paint(dialog);
        return result != FALSE;
    case WM_NOTIFY:
        if (reinterpret_cast<NMHDR*>(lp)->code != NM_CUSTOMDRAW ||
            !drawAction(dialog, *reinterpret_cast<NMCUSTOMDRAW*>(lp))) return false;
        SetWindowLongPtrW(dialog, DWLP_MSGRESULT, CDRF_SKIPDEFAULT);
        result = TRUE;
        return true;
    case WM_DPICHANGED: case WM_THEMECHANGED: case WM_SETTINGCHANGE:
        // Dialog Manager first rescales its controls with PerMonitorV2.
        PostMessageW(dialog, refreshDisplay, 0, 0);
        return false;
    case refreshDisplay:
        refresh(dialog);
        result = TRUE;
        return true;
    default:
        return false;
    }
}
