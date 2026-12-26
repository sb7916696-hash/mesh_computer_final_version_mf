#include <stdio.h>
#include <windows.h>
static LRESULT CALLBACK act(HWND w, UINT m, WPARAM a, LPARAM b) { if (m == WM_TIMER) DestroyWindow(w); if (m == WM_DESTROY) PostQuitMessage(0); return DefWindowProcA(w, m, a, b); }
int WINAPI WinMain(HINSTANCE i, HINSTANCE p, LPSTR c, int s) {
  char name[256], text[300]; DWORD size = 256; GetComputerNameA(name, &size); sprintf(text, "ran on %s", name);
  WNDCLASSA k = {0}; k.lpfnWndProc = act; k.hInstance = i; k.lpszClassName = "meshtest"; k.hbrBackground = (HBRUSH)6; RegisterClassA(&k);
  HWND w = CreateWindowA("meshtest", text, WS_OVERLAPPEDWINDOW | WS_VISIBLE, 200, 200, 500, 300, 0, 0, i, 0); SetTimer(w, 1, 12000, 0);
  MSG m; while (GetMessageA(&m, 0, 0, 0) > 0) DispatchMessageA(&m);
  FILE *f = fopen("out\\window.txt", "w"); fprintf(f, "%s\n", text); fclose(f); return 0; }
