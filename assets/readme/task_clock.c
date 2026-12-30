#include <linux/perf_event.h>
#include <sys/syscall.h>
#include <unistd.h>

int child_clock(int pid) {
    struct perf_event_attr attr = {
        .type = PERF_TYPE_SOFTWARE,
        .size = sizeof(attr),
        .config = PERF_COUNT_SW_TASK_CLOCK,
        .disabled = 1,
        .inherit = 1,
        .exclude_kernel = 1,
        .enable_on_exec = 1,
    };
    return syscall(SYS_perf_event_open, &attr, pid, -1, -1, PERF_FLAG_FD_CLOEXEC);
}
