// Loaded into rustc with LD_PRELOAD on a system with glibc. It writes one line for each call that
// code of a proc macro makes to a function that reads or changes the world. The loader binds the
// calls of rustc and of its libraries to the same functions, and the return address tells them
// apart.
//
// chugun-watch/src/imports.rs lists the functions that a macro may import without a line here.

#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <grp.h>
#include <link.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>

#include "line.h"

#define MAX_IMAGES 1024
struct image {
  uintptr_t start, end;
  // Empty for an image that is no macro.
  char path[PATH_MAX];
};
static struct image *images;
static atomic_int image_count;
static char sysroot[PATH_MAX];
// True while the images that the process started with are added. rustc loads each macro later.
static int starting = 1;

// The function that this library stands in front of. A library of the process can call it before
// `begin` runs.
#define NEXT(name) FIND(name, dlsym(RTLD_NEXT, #name))
// For a function that got another meaning in a later glibc on x86-64. Before glibc 2.36, `dlsym`
// gives the first version of it here, and programs use the last one. Another architecture has only
// one version.
#define NEXT_SINCE(name, version)                                        \
  FIND(name, dlvsym(RTLD_NEXT, #name, version) ?: dlsym(RTLD_NEXT, #name))
#define PID() NEXT(getpid)()
#define FIND(name, search)                                               \
  ({                                                                     \
    static _Atomic(void *) next;                                         \
    void *found = atomic_load_explicit(&next, memory_order_acquire);     \
    if (!found) {                                                        \
      found = search;                                                    \
      if (!found) abort();                                               \
      atomic_store_explicit(&next, found, memory_order_release);         \
    }                                                                    \
    (__typeof__(&name))found;                                            \
  })

static int is_macro(const char *path) {
  size_t root = strlen(sysroot);
  return !starting && strncmp(path, "/usr/lib", 8) && strncmp(path, "/lib", 4) &&
         !(root && !strncmp(path, sysroot, root) && path[root] == '/');
}

// The loader calls this with its lock held, so one thread at a time adds an image.
static int add(struct dl_phdr_info *info, size_t size, void *failed) {
  (void)size;
  uintptr_t start = UINTPTR_MAX, end = 0;
  for (int i = 0; i < info->dlpi_phnum; i++) {
    const ElfW(Phdr) *header = &info->dlpi_phdr[i];
    if (header->p_type != PT_LOAD) continue;
    uintptr_t from = info->dlpi_addr + header->p_vaddr;
    if (from < start) start = from;
    if (from + header->p_memsz > end) end = from + header->p_memsz;
  }
  int count = atomic_load(&image_count);
  for (int i = 0; i < count; i++)
    if (images[i].start == start && images[i].end == end) return 0;
  if (count == MAX_IMAGES) {
    *(int *)failed = 1;
    return 1;
  }
  struct image *image = &images[count];
  char path[PATH_MAX];
  if (info->dlpi_name[0] && NEXT_SINCE(realpath, "GLIBC_2.3")(info->dlpi_name, path) && is_macro(path))
    strcpy(image->path, path);
  image->start = start;
  image->end = end;
  atomic_store_explicit(&image_count, count + 1, memory_order_release);
  return 0;
}

static const struct image *known(uintptr_t at) {
  int count = atomic_load_explicit(&image_count, memory_order_acquire);
  for (int i = 0; i < count; i++)
    if (at >= images[i].start && at < images[i].end) return &images[i];
  return NULL;
}

// The macro whose code is at the address.
static const struct image *macro_at(const void *address) {
  const struct image *image = known((uintptr_t)address);
  if (!image) {
    int failed = 0;
    NEXT(dl_iterate_phdr)(&add, &failed);
    if (failed) line('W', "unknown", "too many images");
    image = known((uintptr_t)address);
  }
  return image && image->path[0] ? image : NULL;
}

static void report(char kind, const void *address, const char *argument) {
  if (log_fd < 0) return;
  int saved = errno;
  const struct image *macro = macro_at(address);
  if (macro) line(kind, macro->path, argument);
  errno = saved;
}

// The compiler starts programs too, and a lint of clippy reads what one of them answers.
static void report_child(const void *address, const char *name) {
  if (log_fd < 0) return;
  int saved = errno;
  const struct image *macro = macro_at(address);
  line(macro ? 'W' : 'C', macro ? macro->path : "compiler", name);
  errno = saved;
}

static int is_compiler(struct dl_phdr_info *info, size_t size, void *data) {
  (void)size, (void)data;
  return strstr(info->dlpi_name, "/librustc_driver") != NULL;
}

__attribute__((constructor)) static void begin(void) {
  // A proxy such as the one of rustup, or a script, starts rustc in its place or as a child. Only
  // the process that holds the compiler loads macros, so any other one leaves the variables alone.
  if (!NEXT(dl_iterate_phdr)(&is_compiler, NULL)) return;
  const char *file = NEXT(getenv)("CHUGUN_WATCH_LOG");
  const char *root = NEXT(getenv)("CHUGUN_WATCH_SYSROOT");
  if (!file || !root || !NEXT_SINCE(realpath, "GLIBC_2.3")(root, sysroot)) return;
  images = calloc(MAX_IMAGES, sizeof *images);
  int fd = NEXT(open)(file, O_WRONLY | O_APPEND | O_CLOEXEC);
  // The linker and other children must not load this library or see its variables.
  unsetenv("LD_PRELOAD");
  unsetenv("CHUGUN_WATCH_LOG");
  unsetenv("CHUGUN_WATCH_SYSROOT");
  int failed = 0;
  if (!images || fd < 0) return;
  NEXT(dl_iterate_phdr)(&add, &failed);
  if (failed) return;
  starting = 0;
  watched = PID();
  log_fd = fd;
  line('S', "watch", "1");
}

char *getenv(const char *name) {
  report('E', CALLER, name);
  return NEXT(getenv)(name);
}

char *secure_getenv(const char *name) {
  report('E', CALLER, name);
  return NEXT(secure_getenv)(name);
}

#define MODE(flags, last)                           \
  mode_t mode = 0;                                  \
  if ((flags) & (O_CREAT | __O_TMPFILE)) {          \
    va_list list;                                   \
    va_start(list, last);                           \
    mode = (mode_t)va_arg(list, int);               \
    va_end(list);                                   \
  }

int open(const char *path, int flags, ...) {
  MODE(flags, flags)
  report(writes(flags) ? 'W' : 'R', CALLER, path);
  return NEXT(open)(path, flags, mode);
}

int open64(const char *path, int flags, ...) {
  MODE(flags, flags)
  report(writes(flags) ? 'W' : 'R', CALLER, path);
  return NEXT(open64)(path, flags, mode);
}

// A path that starts at the working directory or at the root. The others start at a descriptor.
static int stands_alone(int at, const char *path) {
  return at == AT_FDCWD || path[0] == '/';
}

int openat(int at, const char *path, int flags, ...) {
  MODE(flags, flags)
  report(stands_alone(at, path) && !writes(flags) ? 'R' : 'W', CALLER, path);
  return NEXT(openat)(at, path, flags, mode);
}

int openat64(int at, const char *path, int flags, ...) {
  MODE(flags, flags)
  report(stands_alone(at, path) && !writes(flags) ? 'R' : 'W', CALLER, path);
  return NEXT(openat64)(at, path, flags, mode);
}

#undef stat
#undef stat64
int stat(const char *restrict path, struct stat *restrict out) {
  report('T', CALLER, path);
  return NEXT(stat)(path, out);
}

int stat64(const char *restrict path, struct stat64 *restrict out) {
  report('T', CALLER, path);
  return NEXT(stat64)(path, out);
}

int lstat(const char *restrict path, struct stat *restrict out) {
  report('T', CALLER, path);
  return NEXT(lstat)(path, out);
}

int lstat64(const char *restrict path, struct stat64 *restrict out) {
  report('T', CALLER, path);
  return NEXT(lstat64)(path, out);
}

int fstatat(int at, const char *restrict path, struct stat *restrict out, int flags) {
  report(stands_alone(at, path) ? 'T' : 'W', CALLER, path);
  return NEXT(fstatat)(at, path, out, flags);
}

int fstatat64(int at, const char *restrict path, struct stat64 *restrict out, int flags) {
  report(stands_alone(at, path) ? 'T' : 'W', CALLER, path);
  return NEXT(fstatat64)(at, path, out, flags);
}

// An empty path asks about the descriptor, which a watched call opened. The standard library of Rust
// passes no path at all to find out whether the kernel has the call. The header does not permit
// that, so this function has another name in C.
int extended(int at, const char *path, int flags, unsigned mask, struct statx *out) __asm__("statx");
int extended(int at, const char *path, int flags, unsigned mask, struct statx *out) {
  if (path && (path[0] || !(flags & AT_EMPTY_PATH)))
    report(stands_alone(at, path) ? 'T' : 'W', CALLER, path);
  return NEXT(statx)(at, path, flags, mask, out);
}

int access(const char *path, int mode) {
  report('T', CALLER, path);
  return NEXT(access)(path, mode);
}

DIR *opendir(const char *path) {
  report('D', CALLER, path);
  return NEXT(opendir)(path);
}

ssize_t readlink(const char *restrict path, char *restrict out, size_t size) {
  report('P', CALLER, path);
  return NEXT(readlink)(path, out, size);
}

char *realpath(const char *restrict path, char *restrict out) {
  report('P', CALLER, path);
  return NEXT_SINCE(realpath, "GLIBC_2.3")(path, out);
}

char *getcwd(char *out, size_t size) {
  EFFECT("getcwd");
  return NEXT(getcwd)(out, size);
}

int clock_gettime(clockid_t clock, struct timespec *out) {
  EFFECT("clock_gettime");
  return NEXT(clock_gettime)(clock, out);
}

int dl_iterate_phdr(int (*callback)(struct dl_phdr_info *, size_t, void *), void *data) {
  EFFECT("dl_iterate_phdr");
  return NEXT(dl_iterate_phdr)(callback, data);
}

int isatty(int fd) {
  EFFECT("isatty");
  return NEXT(isatty)(fd);
}

int connect(int fd, const struct sockaddr *address, socklen_t size) {
  EFFECT("connect");
  return NEXT(connect)(fd, address, size);
}

pid_t fork(void) {
  report_child(CALLER, "fork");
  return NEXT(fork)();
}

int posix_spawnp(pid_t *restrict pid, const char *restrict file,
                 const posix_spawn_file_actions_t *restrict actions,
                 const posix_spawnattr_t *restrict attributes, char *const argv[restrict],
                 char *const envp[restrict]) {
  report_child(CALLER, "posix_spawnp");
  return NEXT_SINCE(posix_spawnp, "GLIBC_2.15")(pid, file, actions, attributes, argv, envp);
}

// `pidfd_spawnp` of a new glibc has no line here, because an old one lacks it. The macro learns
// nothing from such a process before it waits.
int waitid(idtype_t type, id_t id, siginfo_t *out, int options) {
  report_child(CALLER, "waitid");
  return NEXT(waitid)(type, id, out, options);
}

pid_t waitpid(pid_t pid, int *out, int options) {
  report_child(CALLER, "waitpid");
  return NEXT(waitpid)(pid, out, options);
}

int mkdir(const char *path, mode_t mode) {
  EFFECT("mkdir");
  return NEXT(mkdir)(path, mode);
}

int unlink(const char *path) {
  EFFECT("unlink");
  return NEXT(unlink)(path);
}

int rename(const char *from, const char *to) {
  EFFECT("rename");
  return NEXT(rename)(from, to);
}

int chdir(const char *path) {
  EFFECT_BEFORE_FORK("chdir");
  return NEXT(chdir)(path);
}

int chroot(const char *path) {
  EFFECT_BEFORE_FORK("chroot");
  return NEXT(chroot)(path);
}

int dup2(int from, int to) {
  EFFECT_BEFORE_FORK("dup2");
  return NEXT(dup2)(from, to);
}

int execvp(const char *file, char *const argv[]) {
  EFFECT_BEFORE_FORK("execvp");
  return NEXT(execvp)(file, argv);
}

int setgid(gid_t group) {
  EFFECT_BEFORE_FORK("setgid");
  return NEXT(setgid)(group);
}

int setgroups(size_t count, const gid_t *groups) {
  EFFECT_BEFORE_FORK("setgroups");
  return NEXT(setgroups)(count, groups);
}

int setpgid(pid_t pid, pid_t group) {
  EFFECT_BEFORE_FORK("setpgid");
  return NEXT(setpgid)(pid, group);
}

pid_t setsid(void) {
  EFFECT_BEFORE_FORK("setsid");
  return NEXT(setsid)();
}

int setuid(uid_t user) {
  EFFECT_BEFORE_FORK("setuid");
  return NEXT(setuid)(user);
}

sighandler_t signal(int number, sighandler_t handler) {
  EFFECT_BEFORE_FORK("signal");
  return NEXT(signal)(number, handler);
}

pid_t getpid(void) {
  EFFECT_BEFORE_FORK("getpid");
  return NEXT(getpid)();
}

int kill(pid_t pid, int number) {
  EFFECT("kill");
  return NEXT(kill)(pid, number);
}

int ioctl(int fd, unsigned long request, ...) {
  va_list list;
  va_start(list, request);
  void *argument = va_arg(list, void *);
  va_end(list);
  if (!is_plain_request(request)) EFFECT("ioctl");
  return NEXT(ioctl)(fd, request, argument);
}

// The standard library makes some calls by number. A lock and a seed of a hash map tell a macro
// nothing. The arguments are in registers, so passing six of them on is right for each call.
long numbered(long number, long a, long b, long c, long d, long e, long f) __asm__("syscall");
long numbered(long number, long a, long b, long c, long d, long e, long f) {
  if (number != SYS_futex && number != SYS_getrandom && number != SYS_gettid) EFFECT("syscall");
  return NEXT(syscall)(number, a, b, c, d, e, f);
}
