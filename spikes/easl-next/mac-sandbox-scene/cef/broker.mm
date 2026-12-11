#import <Cocoa/Cocoa.h>

#include <Carbon/Carbon.h>
#include <array>
#include <charconv>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dispatch/dispatch.h>
#include <fcntl.h>
#include <string_view>
#include <unistd.h>

#include "include/cef_app.h"
#include "include/cef_application_mac.h"
#include "include/cef_client.h"
#include "include/wrapper/cef_library_loader.h"

#include "fixture.h"

@interface ProofApplication : NSApplication <CefAppProtocol>
@property(nonatomic, getter=isHandlingSendEvent) BOOL handlingSendEvent;
@end
@implementation ProofApplication
- (void)sendEvent:(NSEvent*)event {
  CefScopedSendingEvent scope;
  [super sendEvent:event];
}
@end

namespace {
using namespace proof;
constexpr int kStreamFailure = 75;

bool TakeInt(std::string_view& line, int& value) {
  if (line.empty()) return false;
  const auto end = line.find(' ');
  if (end != std::string_view::npos && end + 1 == line.size()) return false;
  const auto token = line.substr(0, end);
  const auto last = token.data() + token.size();
  const auto parsed = std::from_chars(token.data(), last, value);
  if (parsed.ec != std::errc{} || parsed.ptr != last) return false;
  line = end == std::string_view::npos ? std::string_view{} : line.substr(end + 1);
  return true;
}

bool Nonblocking(int fd) {
  const int flags = fcntl(fd, F_GETFL);
  return flags >= 0 && fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

class Client final : public CefClient, public CefRenderHandler, public CefLifeSpanHandler,
                     public CefDisplayHandler, public CefRequestHandler {
 public:
  explicit Client(int frame_fd) : frame_fd_(frame_fd) {}

  void Open() {
    CefWindowInfo window;
    window.SetAsWindowless(nullptr);
    browser_ = CefBrowserHost::CreateBrowserSync(window, this, FixtureUrl(),
                                                 CefBrowserSettings(), nullptr, nullptr);
    if (!browser_) {
      fprintf(stderr, "windowless_browser_create_failed\n");
      result_ = kStreamFailure;
      dispatch_async(dispatch_get_main_queue(), ^{ CefQuitMessageLoop(); });
      return;
    }

    const auto queue = dispatch_get_main_queue();
    input_ = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, STDIN_FILENO, 0, queue);
    writer_ = dispatch_source_create(DISPATCH_SOURCE_TYPE_WRITE, frame_fd_, 0, queue);
    timer_ = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, queue);
    dispatch_source_set_event_handler(input_, ^{ ReadInput(); });
    dispatch_source_set_event_handler(writer_, ^{ FlushFrame(); });
    dispatch_source_set_event_handler(timer_, ^{
      if (phase_ == Phase::kClosing) {
        if (pending_) Fail("frame_drain_timeout", false);
      } else if (!frames_) {
        Fail("fixture_startup_timeout");
      }
    });
    Deadline(15 * NSEC_PER_SEC);
    dispatch_resume(timer_);
    dispatch_resume(input_);
  }

  int Result() const { return result_ ? result_ : (frames_ ? 0 : kStreamFailure); }

  CefRefPtr<CefRenderHandler> GetRenderHandler() override { return this; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() override { return this; }
  CefRefPtr<CefDisplayHandler> GetDisplayHandler() override { return this; }
  CefRefPtr<CefRequestHandler> GetRequestHandler() override { return this; }

  void GetViewRect(CefRefPtr<CefBrowser>, CefRect& rect) override {
    rect = CefRect(0, 0, kWidth, kHeight);
  }

  bool GetScreenInfo(CefRefPtr<CefBrowser>, CefScreenInfo& screen) override {
    const CefRect rect(0, 0, kWidth, kHeight);
    screen.Set(1.0f, 32, 8, false, rect, rect);
    return true;
  }

  bool OnBeforeBrowse(CefRefPtr<CefBrowser>, CefRefPtr<CefFrame> frame,
                      CefRefPtr<CefRequest> request, bool, bool) override {
    return !frame->IsMain() || request->GetURL() != FixtureUrl();
  }

  void OnBeforeClose(CefRefPtr<CefBrowser>) override {
    if (phase_ != Phase::kClosing || pending_) result_ = kStreamFailure;
    phase_ = Phase::kClosing;
    dispatch_source_cancel(input_);
    dispatch_source_cancel(timer_);
    dispatch_source_cancel(writer_);
    if (!pending_) dispatch_resume(writer_);
    browser_ = nullptr;
    fprintf(stderr, "cef_browser_closed frames=%zu\n", frames_);
    CefQuitMessageLoop();
  }

  void OnRenderProcessTerminated(CefRefPtr<CefBrowser>, TerminationStatus status,
                                 int error, const CefString&) override {
    if (phase_ == Phase::kClosing) return;
    fprintf(stderr, "renderer_terminated pid=%d status=%d error=%d\n", renderer_pid_, status, error);
    Fail("renderer_terminated");
  }

  bool OnProcessMessageReceived(CefRefPtr<CefBrowser>, CefRefPtr<CefFrame> frame,
                                CefProcessId source, CefRefPtr<CefProcessMessage> message) override {
    if (message->GetName() != kAdmissionMessage) return false;
    if (phase_ == Phase::kClosing) return true;
    const auto args = message->GetArgumentList();
    if (source != PID_RENDERER || !frame->IsMain() || !args || args->GetSize() != 3 ||
        args->GetType(0) != VTYPE_INT || args->GetType(1) != VTYPE_INT || args->GetType(2) != VTYPE_INT) {
      Fail("renderer_admission_message");
      return true;
    }
    const int pid = args->GetInt(0);
    const int euid = args->GetInt(1);
    const int error = args->GetInt(2);
    if (pid <= 0 || pid > kMaxTag || pid == getpid() || euid != static_cast<int>(geteuid()) ||
        !Denied(error) || (renderer_pid_ && renderer_pid_ != pid)) {
      fprintf(stderr, "renderer_admission_rejected pid=%d euid=%d errno=%d\n", pid, euid, error);
      Fail("renderer_admission_policy");
      return true;
    }
    if (!renderer_pid_) {
      renderer_pid_ = pid;
      fprintf(stderr, "renderer_admitted pid=%d euid=%d errno=%d tag=%06x\n",
              pid, euid, error, static_cast<unsigned>(pid));
    }
    return true;
  }

  bool OnConsoleMessage(CefRefPtr<CefBrowser>, cef_log_severity_t, const CefString& message,
                        const CefString&, int) override {
    const std::string text = message.ToString();
    if (!text.starts_with(kDomPrefix)) return false;
    fprintf(stderr, "WEB %s\n", text.c_str() + sizeof(kDomPrefix) - 1);
    return true;
  }

  void OnPaint(CefRefPtr<CefBrowser>, PaintElementType type, const RectList& dirty,
               const void* buffer, int width, int height) override {
    if (phase_ == Phase::kClosing || !renderer_pid_ || type != PET_VIEW) return;
    if (width != kWidth || height != kHeight) {
      fprintf(stderr, "cef_paint_unexpected_size width=%d height=%d\n", width, height);
      Fail("frame_size");
      return;
    }
    const auto* pixels = static_cast<const uint8_t*>(buffer);
    const auto* tag = pixels + kTagOffset;
    const int pid = (tag[2] << 16) | (tag[1] << 8) | tag[0];
    if (tag[3] != 255 || pid != renderer_pid_) {
      if (phase_ == Phase::kStreaming) {
        fprintf(stderr, "cef_paint_tag_mismatch expected_pid=%d actual_rgb=%06x alpha=%u\n",
                renderer_pid_, static_cast<unsigned>(pid), static_cast<unsigned>(tag[3]));
        Fail("frame_tag");
      }
      return;
    }
    if (phase_ == Phase::kWarming) {
      phase_ = Phase::kStreaming;
      fprintf(stderr, "cef_paint width=%d height=%d format=BGRA bytes=%d dirty=%zu renderer_pid=%d tag=%06x\n",
              width, height, kFrameBytes, dirty.size(), pid, static_cast<unsigned>(pid));
    }

    // Finish a short write before accepting another paint; CEF owns its buffer.
    if (pending_) return;
    const ssize_t count = WriteFrameBytes(pixels, kFrameBytes);
    if (count < 0) {
      Fail("frame_write", false);
    } else if (count == kFrameBytes) {
      FrameWritten();
    } else {
      pending_ = kFrameBytes - count;
      memcpy(bytes_.data() + count, pixels + count, pending_);
      dispatch_resume(writer_);
    }
  }

 private:
  enum class Phase { kWarming, kStreaming, kClosing };

  void Deadline(uint64_t delay) {
    const auto when = delay ? dispatch_time(DISPATCH_TIME_NOW, delay) : DISPATCH_TIME_FOREVER;
    dispatch_source_set_timer(timer_, when, DISPATCH_TIME_FOREVER, 0);
  }

  void Close(bool drain = true) {
    if (phase_ == Phase::kClosing && drain) return;
    phase_ = Phase::kClosing;
    dispatch_source_cancel(input_);
    if (drain && pending_) {
      Deadline(2 * NSEC_PER_SEC);
      return;
    }
    Deadline(0);
    if (pending_) {
      pending_ = 0;
      dispatch_suspend(writer_);
    }
    browser_->GetHost()->CloseBrowser(true);
  }

  void Fail(const char* reason, bool drain = true) {
    fprintf(stderr, "cef_broker_failed reason=%s pending=%zu\n", reason, pending_);
    result_ = kStreamFailure;
    Close(drain);
  }

  ssize_t WriteFrameBytes(const uint8_t* data, size_t size) {
    ssize_t count;
    do { count = write(frame_fd_, data, size); } while (count < 0 && errno == EINTR);
    if (count < 0 && errno == EAGAIN) return 0;
    if (count < 0) fprintf(stderr, "cef_frame_pipe errno=%d\n", errno);
    return count;
  }

  void FrameWritten() {
    if (++frames_ == 1) Deadline(0);
  }

  void FlushFrame() {
    const auto count = WriteFrameBytes(bytes_.data() + kFrameBytes - pending_, pending_);
    if (count < 0) {
      Fail("frame_write", false);
      return;
    }
    pending_ -= count;
    if (pending_) return;
    FrameWritten();
    dispatch_suspend(writer_);
    if (phase_ == Phase::kClosing) Close(false);
  }

  void ReadInput() {
    char chunk[512];
    ssize_t count;
    do { count = read(STDIN_FILENO, chunk, sizeof(chunk)); } while (count < 0 && errno == EINTR);
    if (count < 0 && errno == EAGAIN) return;
    if (count < 0 || (count == 0 && line_size_ != 0)) {
      Fail("command_pipe");
      return;
    }
    if (count == 0) {
      Close();
      return;
    }
    for (ssize_t i = 0; i < count; ++i) {
      if (chunk[i] == '\n') {
        const auto line = std::string_view(line_.data(), line_size_);
        line_size_ = 0;
        if (line == "quit") { Close(); return; }
        if (phase_ != Phase::kStreaming || !SendInput(line)) {
          Fail("command_protocol_or_not_ready");
          return;
        }
      } else {
        if (line_size_ == line_.size()) { Fail("command_too_long"); return; }
        line_[line_size_++] = chunk[i];
      }
    }
  }

  bool SendInput(std::string_view line) {
    const auto host = browser_->GetHost();
    if (line.size() == 5 && line.starts_with("key ") && line[4] >= 'a' && line[4] <= 'z') {
      static constexpr int kMacKeyCodes[] = {
        kVK_ANSI_A, kVK_ANSI_B, kVK_ANSI_C, kVK_ANSI_D, kVK_ANSI_E, kVK_ANSI_F,
        kVK_ANSI_G, kVK_ANSI_H, kVK_ANSI_I, kVK_ANSI_J, kVK_ANSI_K, kVK_ANSI_L,
        kVK_ANSI_M, kVK_ANSI_N, kVK_ANSI_O, kVK_ANSI_P, kVK_ANSI_Q, kVK_ANSI_R,
        kVK_ANSI_S, kVK_ANSI_T, kVK_ANSI_U, kVK_ANSI_V, kVK_ANSI_W, kVK_ANSI_X,
        kVK_ANSI_Y, kVK_ANSI_Z,
      };
      const char key = line[4];
      CefKeyEvent event;
      event.character = event.unmodified_character = key;
      event.native_key_code = kMacKeyCodes[key - 'a'];
      event.windows_key_code = 'A' + (key - 'a');
      for (const auto type : {KEYEVENT_RAWKEYDOWN, KEYEVENT_CHAR, KEYEVENT_KEYUP}) {
        event.type = type;
        host->SendKeyEvent(event);
      }
      fprintf(stderr, "cef_input key=%c events=raw,char,up\n", key);
      return true;
    }

    const bool click = line.starts_with("click ");
    if (!click && !line.starts_with("wheel ")) return false;
    line.remove_prefix(6);
    CefMouseEvent mouse;
    if (!TakeInt(line, mouse.x) || !TakeInt(line, mouse.y) || mouse.x < 0 || mouse.x >= kWidth ||
        mouse.y < 0 || mouse.y >= kHeight) return false;
    if (click) {
      if (!line.empty()) return false;
      host->SetFocus(true);
      mouse.modifiers = EVENTFLAG_LEFT_MOUSE_BUTTON;
      host->SendMouseClickEvent(mouse, MBT_LEFT, false, 1);
      mouse.modifiers = 0;
      host->SendMouseClickEvent(mouse, MBT_LEFT, true, 1);
      fprintf(stderr, "cef_input click x=%d y=%d\n", mouse.x, mouse.y);
    } else {
      int dy;
      if (!TakeInt(line, dy) || !line.empty()) return false;
      host->SendMouseWheelEvent(mouse, 0, dy);
      fprintf(stderr, "cef_input wheel x=%d y=%d dy=%d\n", mouse.x, mouse.y, dy);
    }
    return true;
  }

  const int frame_fd_;
  Phase phase_ = Phase::kWarming;
  int renderer_pid_ = 0;
  int result_ = 0;
  size_t frames_ = 0;
  CefRefPtr<CefBrowser> browser_;
  dispatch_source_t input_ = nullptr;
  dispatch_source_t writer_ = nullptr;
  dispatch_source_t timer_ = nullptr;
  std::array<uint8_t, kFrameBytes> bytes_;
  size_t pending_ = 0;
  std::array<char, 64> line_;
  size_t line_size_ = 0;
  IMPLEMENT_REFCOUNTING(Client);
};

class App final : public CefApp, public CefBrowserProcessHandler {
 public:
  App(CefRefPtr<Client> client, const char* sentinel) : client_(client), sentinel_(sentinel) {}
  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() override { return this; }

  void OnBeforeCommandLineProcessing(const CefString& type, CefRefPtr<CefCommandLine> command) override {
    if (!type.empty()) return;
    command->AppendSwitch("disable-gpu");
    command->AppendSwitch("disable-background-networking");
    command->AppendSwitch("disable-component-update");
    command->AppendSwitchWithValue("enable-logging", "stderr");
    command->AppendSwitchWithValue("force-color-profile", "srgb");
  }

  void OnBeforeChildProcessLaunch(CefRefPtr<CefCommandLine> command) override {
    if (command->GetSwitchValue("type") == "renderer") {
      command->AppendSwitchWithValue("cef-proof-sentinel", sentinel_);
    }
  }

  void OnContextInitialized() override { client_->Open(); }

 private:
  CefRefPtr<Client> client_;
  const char* const sentinel_;
  IMPLEMENT_REFCOUNTING(App);
};
}  // namespace

int main(int argc, char* argv[]) {
  const char* guest = getenv("EASL_GUI_GUEST");
  const char* output = getenv("EASL_SCENE_OUTPUT");
  const char* sentinel = getenv("EASL_CEF_SENTINEL");
  if (argc != 1 || !guest || strcmp(guest, "agent-gui") != 0 ||
      !output || output[0] != '/' || !sentinel || sentinel[0] != '/') return 65;

  const int fd = open(sentinel, O_RDONLY | O_CLOEXEC);
  char byte;
  const auto count = fd < 0 ? -1 : read(fd, &byte, 1);
  const int error = count < 0 ? errno : 0;
  if (fd >= 0) close(fd);
  fprintf(stderr, "broker_sentinel pid=%d euid=%u fd=%d errno=%d result=%s\n",
          getpid(), geteuid(), fd, error, count > 0 ? "readable" : "rejected");
  if (count <= 0) return 66;

  const int frame_fd = fcntl(STDOUT_FILENO, F_DUPFD_CLOEXEC, 3);
  if (frame_fd < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0 ||
      !Nonblocking(STDIN_FILENO) || !Nonblocking(frame_fd) || signal(SIGPIPE, SIG_IGN) == SIG_ERR) {
    fprintf(stderr, "broker_pipe_setup_failed errno=%d\n", errno);
    return 67;
  }

  CefScopedLibraryLoader loader;
  if (!loader.LoadInMain()) return 68;
  @autoreleasepool {
    [ProofApplication sharedApplication];
    if (![NSApp isKindOfClass:[ProofApplication class]]) return 69;

    CefSettings settings;
    settings.no_sandbox = false;
    settings.windowless_rendering_enabled = true;
    CefString(&settings.root_cache_path) = std::string(output) + "/cache";
    CefString(&settings.log_file) = std::string(output) + "/cef.log";
    const CefRefPtr<Client> client = new Client(frame_fd);
    const CefRefPtr<App> app = new App(client, sentinel);
    if (!CefInitialize(CefMainArgs(argc, argv), settings, app, nullptr)) {
      const int code = CefGetExitCode();
      fprintf(stderr, "cef_init_failed code=%d\n", code);
      return code ? code : kStreamFailure;
    }

    fprintf(stderr, "cef_browser_initialized pid=%d no_sandbox=%d osr=1\n", getpid(), settings.no_sandbox);
    CefRunMessageLoop();
    const int result = client->Result();
    CefShutdown();
    fprintf(stderr, "cef_shutdown pid=%d result=%d\n", getpid(), result);
    return result;
  }
}
