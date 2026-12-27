// Loaded into rustc with DYLD_INSERT_LIBRARIES. It writes one line for each call that code of a
// proc-macro dylib makes to a function that reads or changes the world. rustc and the system
// libraries make the same calls, and the return address tells them apart.
//
// chugun-watch/src/imports.rs lists the functions that a macro may import without a line here.

#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <sys/sysctl.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#include "line.h"

#define PID() getpid()

extern char ***_NSGetEnviron(void);

#define INTERPOSE(replacement, original)                                                \
  __attribute__((used)) static const struct { const void *r, *o; } interpose_##replacement \
      __attribute__((section("__DATA,__interpose"))) = {(const void *)&replacement,       \
                                                        (const void *)&original}

#define MAX_IMAGES 1024
struct image {
  uintptr_t start, end;
  char path[PATH_MAX];
};
static struct image *images;
static atomic_int image_count;
static char sysroot[PATH_MAX];

static const struct image *caller_of(const void *address) {
  uintptr_t at = (uintptr_t)address;
  int count = atomic_load_explicit(&image_count, memory_order_acquire);
  for (int i = 0; i < count; i++)
    if (at >= images[i].start && at < images[i].end) return &images[i];
  return NULL;
}

static void report(char kind, const void *address, const char *argument) {
  const struct image *image = caller_of(address);
  if (image) line(kind, image->path, argument);
}

// The compiler starts programs too, and a lint of clippy reads what one of them answers.
static void report_child(const void *address, const char *name) {
  const struct image *image = caller_of(address);
  line(image ? 'W' : 'C', image ? image->path : "compiler", name);
}

static void added(const struct mach_header *header, intptr_t slide) {
  Dl_info info;
  char path[PATH_MAX];
  if (!dladdr(header, &info) || !info.dli_fname || !realpath(info.dli_fname, path))
    // Libraries of the dyld shared cache have no file.
    return;
  if (header->filetype != MH_DYLIB && header->filetype != MH_BUNDLE) return;
  if (!strncmp(path, "/usr/lib/", 9) || !strncmp(path, "/System/", 8)) return;
  size_t root = strlen(sysroot);
  if (root && !strncmp(path, sysroot, root) && path[root] == '/') return;
  uintptr_t end = 0, start = (uintptr_t)header;
  const struct load_command *command =
      (const void *)((const char *)header + sizeof(struct mach_header_64));
  for (uint32_t i = 0; i < header->ncmds; i++) {
    if (command->cmd == LC_SEGMENT_64) {
      const struct segment_command_64 *segment = (const void *)command;
      uintptr_t last = segment->vmaddr + (uintptr_t)slide + segment->vmsize;
      if (!strcmp(segment->segname, SEG_TEXT)) end = last;
    }
    command = (const void *)((const char *)command + command->cmdsize);
  }
  int count = atomic_load(&image_count);
  if (count == MAX_IMAGES || !end) {
    line('W', path, "too many images");
    return;
  }
  images[count].start = start;
  images[count].end = end;
  strlcpy(images[count].path, path, PATH_MAX);
  atomic_store_explicit(&image_count, count + 1, memory_order_release);
}

// A proxy such as the one of rustup, or a script, starts rustc in its place or as a child. Only the
// process that holds the compiler loads macros, so any other one leaves the variables alone.
static int holds_the_compiler(void) {
  for (uint32_t i = 0; i < _dyld_image_count(); i++) {
    const char *name = _dyld_get_image_name(i);
    if (name && strstr(name, "/librustc_driver")) return 1;
  }
  return 0;
}

__attribute__((constructor)) static void begin(void) {
  if (!holds_the_compiler()) return;
  const char *file = getenv("CHUGUN_WATCH_LOG");
  const char *root = getenv("CHUGUN_WATCH_SYSROOT");
  if (!file || !root || !realpath(root, sysroot)) return;
  images = calloc(MAX_IMAGES, sizeof *images);
  int fd = open(file, O_WRONLY | O_APPEND | O_CLOEXEC);
  // The linker and other children must not load this library or see its variables.
  unsetenv("DYLD_INSERT_LIBRARIES");
  unsetenv("CHUGUN_WATCH_LOG");
  unsetenv("CHUGUN_WATCH_SYSROOT");
  if (!images || fd < 0) return;
  Dl_info self;
  char own[PATH_MAX];
  if (!dladdr((const void *)&begin, &self) || !realpath(self.dli_fname, own)) return;
  log_fd = fd;
  watched = PID();
  _dyld_register_func_for_add_image(&added);
  // This library is not in the sysroot, so the callback took it for a macro.
  int count = atomic_load(&image_count);
  for (int i = 0; i < count; i++)
    if (!strcmp(images[i].path, own)) images[i].start = images[i].end = 0;
  line('S', own, "1");
}

static char *my_getenv(const char *name) {
  report('E', CALLER, name);
  return getenv(name);
}
INTERPOSE(my_getenv, getenv);

static int my_open(const char *path, int flags, ...) {
  mode_t mode = 0;
  if (flags & O_CREAT) {
    va_list list;
    va_start(list, flags);
    mode = (mode_t)va_arg(list, int);
    va_end(list);
  }
  report(writes(flags) ? 'W' : 'R', CALLER, path);
  return open(path, flags, mode);
}
INTERPOSE(my_open, open);

static int my_openat(int at, const char *path, int flags, ...) {
  mode_t mode = 0;
  if (flags & O_CREAT) {
    va_list list;
    va_start(list, flags);
    mode = (mode_t)va_arg(list, int);
    va_end(list);
  }
  int plain = (at == AT_FDCWD || path[0] == '/') && !writes(flags);
  report(plain ? 'R' : 'W', CALLER, path);
  return openat(at, path, flags, mode);
}
INTERPOSE(my_openat, openat);

static int my_stat(const char *path, struct stat *out) {
  report('T', CALLER, path);
  return stat(path, out);
}
INTERPOSE(my_stat, stat);

static int my_lstat(const char *path, struct stat *out) {
  report('T', CALLER, path);
  return lstat(path, out);
}
INTERPOSE(my_lstat, lstat);

static int my_fstatat(int at, const char *path, struct stat *out, int flags) {
  int plain = at == AT_FDCWD || path[0] == '/';
  report(plain ? 'T' : 'W', CALLER, path);
  return fstatat(at, path, out, flags);
}
INTERPOSE(my_fstatat, fstatat);

static int my_access(const char *path, int mode) {
  report('T', CALLER, path);
  return access(path, mode);
}
INTERPOSE(my_access, access);

static DIR *my_opendir(const char *path) {
  report('D', CALLER, path);
  return opendir(path);
}
INTERPOSE(my_opendir, opendir);

static ssize_t my_readlink(const char *restrict path, char *restrict out, size_t size) {
  report('P', CALLER, path);
  return readlink(path, out, size);
}
INTERPOSE(my_readlink, readlink);

static char *my_realpath(const char *restrict path, char *restrict out) {
  report('P', CALLER, path);
  return realpath(path, out);
}
INTERPOSE(my_realpath, realpath);

static char *my_getcwd(char *out, size_t size) {
  EFFECT("getcwd");
  return getcwd(out, size);
}
INTERPOSE(my_getcwd, getcwd);

static char ***my_environ(void) {
  EFFECT("environ");
  return _NSGetEnviron();
}
INTERPOSE(my_environ, _NSGetEnviron);

static int my_clock_gettime(clockid_t clock, struct timespec *out) {
  EFFECT("clock_gettime");
  return clock_gettime(clock, out);
}
INTERPOSE(my_clock_gettime, clock_gettime);

static uint64_t my_clock_nsec(clockid_t clock) {
  EFFECT("clock_gettime_nsec_np");
  return clock_gettime_nsec_np(clock);
}
INTERPOSE(my_clock_nsec, clock_gettime_nsec_np);

static int my_gettimeofday(struct timeval *restrict out, void *restrict zone) {
  EFFECT("gettimeofday");
  return gettimeofday(out, zone);
}
INTERPOSE(my_gettimeofday, gettimeofday);

static uint64_t my_mach_time(void) {
  EFFECT("mach_absolute_time");
  return mach_absolute_time();
}
INTERPOSE(my_mach_time, mach_absolute_time);

static const char *my_image_name(uint32_t index) {
  EFFECT("_dyld_get_image_name");
  return _dyld_get_image_name(index);
}
INTERPOSE(my_image_name, _dyld_get_image_name);

static void *my_dlsym(void *handle, const char *name) {
  EFFECT("dlsym");
  return dlsym(handle, name);
}
INTERPOSE(my_dlsym, dlsym);

static int my_isatty(int fd) {
  EFFECT("isatty");
  return isatty(fd);
}
INTERPOSE(my_isatty, isatty);

static int my_sysctlbyname(const char *name, void *old, size_t *size, void *new, size_t length) {
  EFFECT("sysctlbyname");
  return sysctlbyname(name, old, size, new, length);
}
INTERPOSE(my_sysctlbyname, sysctlbyname);

static int my_mkdir(const char *path, mode_t mode) {
  EFFECT("mkdir");
  return mkdir(path, mode);
}
INTERPOSE(my_mkdir, mkdir);

static int my_unlink(const char *path) {
  EFFECT("unlink");
  return unlink(path);
}
INTERPOSE(my_unlink, unlink);

static int my_rename(const char *from, const char *to) {
  EFFECT("rename");
  return rename(from, to);
}
INTERPOSE(my_rename, rename);

static int my_connect(int fd, const struct sockaddr *address, socklen_t size) {
  EFFECT("connect");
  return connect(fd, address, size);
}
INTERPOSE(my_connect, connect);

static pid_t my_fork(void) {
  report_child(CALLER, "fork");
  return fork();
}
INTERPOSE(my_fork, fork);

static pid_t my_waitpid(pid_t pid, int *out, int options) {
  report_child(CALLER, "waitpid");
  return waitpid(pid, out, options);
}
INTERPOSE(my_waitpid, waitpid);

static int my_posix_spawnp(pid_t *restrict pid, const char *restrict file,
                           const posix_spawn_file_actions_t *actions,
                           const posix_spawnattr_t *restrict attributes, char *const argv[restrict],
                           char *const envp[restrict]) {
  report_child(CALLER, "posix_spawnp");
  return posix_spawnp(pid, file, actions, attributes, argv, envp);
}
INTERPOSE(my_posix_spawnp, posix_spawnp);

static int my_chdir(const char *path) {
  EFFECT_BEFORE_FORK("chdir");
  return chdir(path);
}
INTERPOSE(my_chdir, chdir);

static int my_chroot(const char *path) {
  EFFECT_BEFORE_FORK("chroot");
  return chroot(path);
}
INTERPOSE(my_chroot, chroot);

static int my_dup2(int from, int to) {
  EFFECT_BEFORE_FORK("dup2");
  return dup2(from, to);
}
INTERPOSE(my_dup2, dup2);

static int my_execvp(const char *file, char *const argv[]) {
  EFFECT_BEFORE_FORK("execvp");
  return execvp(file, argv);
}
INTERPOSE(my_execvp, execvp);

static int my_setgid(gid_t group) {
  EFFECT_BEFORE_FORK("setgid");
  return setgid(group);
}
INTERPOSE(my_setgid, setgid);

static int my_setgroups(int count, const gid_t *groups) {
  EFFECT_BEFORE_FORK("setgroups");
  return setgroups(count, groups);
}
INTERPOSE(my_setgroups, setgroups);

static int my_setpgid(pid_t pid, pid_t group) {
  EFFECT_BEFORE_FORK("setpgid");
  return setpgid(pid, group);
}
INTERPOSE(my_setpgid, setpgid);

static pid_t my_setsid(void) {
  EFFECT_BEFORE_FORK("setsid");
  return setsid();
}
INTERPOSE(my_setsid, setsid);

static int my_setuid(uid_t user) {
  EFFECT_BEFORE_FORK("setuid");
  return setuid(user);
}
INTERPOSE(my_setuid, setuid);

static sig_t my_signal(int number, sig_t handler) {
  EFFECT_BEFORE_FORK("signal");
  return signal(number, handler);
}
INTERPOSE(my_signal, signal);

static int my_kill(pid_t pid, int number) {
  EFFECT("kill");
  return kill(pid, number);
}
INTERPOSE(my_kill, kill);

static int my_ioctl(int fd, unsigned long request, ...) {
  va_list list;
  va_start(list, request);
  void *argument = va_arg(list, void *);
  va_end(list);
  if (!is_plain_request(request)) EFFECT("ioctl");
  return ioctl(fd, request, argument);
}
INTERPOSE(my_ioctl, ioctl);
