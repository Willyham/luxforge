// Luxforge: the one scheduling boundary the staged RawSpeed patch calls in place
// of an OpenMP region. rawspeed_adapter.cpp defines it.
#pragma once

#include <cstddef>

extern "C" {
// One job. It must not throw: the executor's frames are Rust's.
typedef void (*LfWorker)(void *worker_context, size_t job);
}

namespace luxforge {
// Run `worker(context, job)` once for each job in 0..jobs on the executor the
// current decode was given, or in order on this thread when it was given none,
// and return when every started job has. False when the executor stopped early
// (cancelled or failed): some jobs never ran and the caller must abandon the
// image; the adapter then reports why.
bool parallel_for(size_t jobs, LfWorker worker, void *context) noexcept;
} // namespace luxforge
