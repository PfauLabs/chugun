// The log of a watch. A line is `<kind> TAB <image> TAB <argument> LF`, and
// chugun-watch/src/lib.rs reads it.

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static int log_fd = -1;

static void line(char kind, const char *image, const char *argument) {
  if (log_fd < 0) return;
  int saved = errno;
  char text[2 * PATH_MAX + 16];
  // A line break or a cut would hide the argument, so such a call counts as an effect.
  if (!argument || strpbrk(argument, "\n\t") || strlen(argument) >= PATH_MAX) {
    kind = 'W';
    argument = "unprintable";
  }
  size_t n = 0;
  text[n++] = kind;
  text[n++] = '\t';
  size_t image_length = strlen(image);
  memcpy(text + n, image, image_length);
  n += image_length;
  text[n++] = '\t';
  size_t length = strlen(argument);
  memcpy(text + n, argument, length);
  n += length;
  text[n++] = '\n';
  // Without the line the log would claim less than the macro did.
  if (write(log_fd, text, n) != (ssize_t)n) abort();
  errno = saved;
}

#define CALLER __builtin_return_address(0)
#define EFFECT(name) report('W', CALLER, name)

// The process that began the log. The standard library prepares a child with calls that would change
// the process itself, and there the fork is an effect already. `PID` asks the system, not this library.
static pid_t watched;
#define EFFECT_BEFORE_FORK(name) \
  if (PID() == watched) EFFECT(name)

// These requests change only the descriptor. The standard library makes them for a pipe.
static int is_plain_request(unsigned long request) {
  return request == FIONBIO || request == FIOCLEX;
}

static int writes(int flags) {
  return (flags & O_ACCMODE) != O_RDONLY || (flags & (O_CREAT | O_TRUNC));
}
