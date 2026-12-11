#include <cstdio>
#include <fcntl.h>
#include <string_view>
#include <unistd.h>

#include "include/cef_app.h"
#include "include/cef_sandbox_mac.h"
#include "include/cef_v8.h"
#include "include/wrapper/cef_library_loader.h"

#include "fixture.h"

namespace {
class Renderer final : public CefApp, public CefRenderProcessHandler {
 public:
  explicit Renderer(int denial) : denial_(denial) {}

  CefRefPtr<CefRenderProcessHandler> GetRenderProcessHandler() override { return this; }

  void OnContextCreated(CefRefPtr<CefBrowser>, CefRefPtr<CefFrame> frame,
                        CefRefPtr<CefV8Context> context) override {
    if (!frame->IsMain() || frame->GetURL() != proof::FixtureUrl()) return;

    const int pid = getpid();
    constexpr auto attributes = static_cast<cef_v8_propertyattribute_t>(
        V8_PROPERTY_ATTRIBUTE_READONLY | V8_PROPERTY_ATTRIBUTE_DONTDELETE);
    if (pid <= 0 || pid > proof::kMaxTag ||
        !context->GetGlobal()->SetValue("proofRendererPid", CefV8Value::CreateInt(pid), attributes)) {
      fprintf(stderr, "renderer_pid_export_failed pid=%d\n", pid);
      return;
    }

    auto message = CefProcessMessage::Create(proof::kAdmissionMessage);
    auto args = message->GetArgumentList();
    if (!args->SetInt(0, pid) || !args->SetInt(1, static_cast<int>(geteuid())) ||
        !args->SetInt(2, denial_)) {
      fprintf(stderr, "renderer_admission_message_failed pid=%d\n", pid);
      return;
    }
    fprintf(stderr, "renderer_tag pid=%d euid=%u rgb=%06x\n", pid, geteuid(), static_cast<unsigned>(pid));
    frame->SendProcessMessage(PID_BROWSER, message);
  }

 private:
  const int denial_;
  IMPLEMENT_REFCOUNTING(Renderer);
};
}  // namespace

int main(int argc, char* argv[]) {
  bool renderer = false;
  bool seatbelt = false;
  const char* sentinel = nullptr;
  constexpr std::string_view kPrefix = "--cef-proof-sentinel=";
  for (int i = 1; i < argc; ++i) {
    const std::string_view arg(argv[i]);
    if (arg == "--no-sandbox" || arg.starts_with("--no-sandbox=")) return 70;
    renderer |= arg == "--type=renderer";
    seatbelt |= arg.starts_with("--seatbelt-client=");
    if (arg.starts_with(kPrefix)) sentinel = argv[i] + kPrefix.size();
  }
  if (renderer && (!seatbelt || !sentinel || sentinel[0] != '/')) {
    fprintf(stderr, "renderer_startup_rejected pid=%d euid=%u seatbelt=%d sentinel=%d\n",
            getpid(), geteuid(), seatbelt, sentinel && sentinel[0] == '/');
    return 71;
  }

  CefScopedSandboxContext sandbox;
  const bool initialized = sandbox.Initialize(argc, argv);
  fprintf(stderr, "helper_sandbox pid=%d ppid=%d euid=%u renderer=%d seatbelt=%d cef_initialize=%d\n",
          getpid(), getppid(), geteuid(), renderer, seatbelt, initialized);
  if (!initialized) return 72;

  int denial = 0;
  if (renderer) {
    const int fd = open(sentinel, O_RDONLY | O_CLOEXEC);
    denial = fd < 0 ? errno : 0;
    if (fd >= 0) close(fd);
    fprintf(stderr, "renderer_sentinel pid=%d euid=%u fd=%d errno=%d result=%s\n",
            getpid(), geteuid(), fd, denial, proof::Denied(denial) ? "denied" : "rejected");
    if (!proof::Denied(denial)) return 73;
  }

  CefScopedLibraryLoader loader;
  if (!loader.LoadInHelper()) return 74;
  CefRefPtr<CefApp> app;
  if (renderer) app = new Renderer(denial);
  return CefExecuteProcess(CefMainArgs(argc, argv), app, nullptr);
}
