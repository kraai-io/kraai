#include <linux/perf_event.h>
#include <sys/syscall.h>
#include <unistd.h>

static int child_event(int pid, int cpu, struct perf_event_attr attr) {
    attr.size = sizeof(attr);
    attr.disabled = 1;
    attr.inherit = 1;
    attr.exclude_kernel = 1;
    attr.enable_on_exec = 1;
    return syscall(SYS_perf_event_open, &attr, pid, cpu, -1, PERF_FLAG_FD_CLOEXEC);
}

int child_clock(int pid) {
    return child_event(pid, -1, (struct perf_event_attr){
        .type = PERF_TYPE_SOFTWARE,
        .config = PERF_COUNT_SW_TASK_CLOCK,
    });
}

int child_instructions(int pid) {
    return child_event(pid, -1, (struct perf_event_attr){
        .type = PERF_TYPE_HARDWARE,
        .config = PERF_COUNT_HW_INSTRUCTIONS,
        .read_format = PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING,
    });
}

int child_switches(int pid, int cpu, unsigned int watermark) {
    return child_event(pid, cpu, (struct perf_event_attr){
        .type = PERF_TYPE_SOFTWARE,
        .config = PERF_COUNT_SW_DUMMY,
        .context_switch = 1,
        .watermark = 1,
        .wakeup_watermark = watermark,
    });
}

int read_switches(struct perf_event_mmap_page *page, __u64 counts[2]) {
    __u64 head = __atomic_load_n(&page->data_head, __ATOMIC_ACQUIRE);
    __u64 tail = page->data_tail;
    char *data = (char *)page + page->data_offset;
    const __u64 size = sizeof(struct perf_event_header);
    if ((head - tail) % size || head - tail >= page->data_size - size)
        return -1;

    for (; tail != head; tail += size) {
        struct perf_event_header *record = (void *)(data + tail % page->data_size);
        if (record->type != PERF_RECORD_SWITCH || record->size != size)
            return -1;
        if (record->misc & PERF_RECORD_MISC_SWITCH_OUT) {
            int preempted = (record->misc & PERF_RECORD_MISC_SWITCH_OUT_PREEMPT) != 0;
            counts[preempted]++;
        }
    }

    __atomic_store_n(&page->data_tail, tail, __ATOMIC_RELEASE);
    return 0;
}
