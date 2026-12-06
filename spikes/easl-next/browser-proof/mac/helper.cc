#include <cerrno>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <unistd.h>

#include "include/cef_app.h"
#include "include/cef_sandbox_mac.h"
#include "include/wrapper/cef_library_loader.h"

int main(int argc, char* argv[]) {
  bool renderer = false;
  bool seatbelt = false;
  const char* sentinel = nullptr;
  constexpr char prefix[] = "--cef-proof-sentinel=";
  for (int i = 1; i < argc; ++i) {
    if (strcmp(argv[i], "--no-sandbox") == 0) return 70;
    renderer |= strcmp(argv[i], "--type=renderer") == 0;
    seatbelt |= strncmp(argv[i], "--seatbelt-client=", sizeof("--seatbelt-client=") - 1) == 0;
    if (strncmp(argv[i], prefix, sizeof(prefix) - 1) == 0) sentinel = argv[i] + sizeof(prefix) - 1;
  }
  if (renderer && (!seatbelt || !sentinel)) {
    fprintf(stderr, "renderer_startup_rejected pid=%d seatbelt=%d sentinel=%d\n", getpid(), seatbelt, !!sentinel);
    return 71;
  }

  CefScopedSandboxContext sandbox;
  const bool initialized = sandbox.Initialize(argc, argv);
  fprintf(stderr, "helper_sandbox pid=%d ppid=%d renderer=%d seatbelt=%d cef_initialize=%d\n",
          getpid(), getppid(), renderer, seatbelt, initialized);
  if (!initialized) return 72;

  if (renderer) {
    int fd = open(sentinel, O_RDONLY);
    int error = fd < 0 ? errno : 0;
    if (fd >= 0) close(fd);
    fprintf(stderr, "renderer_sentinel pid=%d euid=%u fd=%d errno=%d (%s)\n",
            getpid(), geteuid(), fd, error, strerror(error));
    if (error != EPERM && error != EACCES) return 73;
  }

  CefScopedLibraryLoader loader;
  if (!loader.LoadInHelper()) return 74;
  return CefExecuteProcess(CefMainArgs(argc, argv), nullptr, nullptr);
}
