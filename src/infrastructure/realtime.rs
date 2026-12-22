//! Thread priority for audio.

/// SCHED_FIFO priority of audio threads.
const PRIORITY: i32 = 20;
const NICE: i32 = -10;

/// Real-time priority for this thread when CAP_SYS_NICE is granted; else nice -10 or nothing.
/// Real-time also needs a real-time CPU budget for the container: hosts with cgroup v2 and
/// real-time group scheduling give containers none, so nice -10 is the usual result there.
pub fn raise_priority() {
    static REPORTED: std::sync::Once = std::sync::Once::new();
    // SAFETY: plain system calls on the calling thread, with a zeroed parameter block
    // (musl's sched_param has extra fields).
    let got = unsafe {
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = PRIORITY;
        if libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) == 0 {
            "real-time (SCHED_FIFO 20)"
        } else if libc::setpriority(libc::PRIO_PROCESS, 0, NICE) == 0 {
            "high (nice -10; the host does not give containers real-time time)"
        } else {
            "normal (no SYS_NICE capability)"
        }
    };
    REPORTED.call_once(|| log::info!("audio thread priority: {got}"));
}
