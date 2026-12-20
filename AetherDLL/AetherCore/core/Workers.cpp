#include "pch.h"
#include "core/Workers.h"

#include <condition_variable>
#include <deque>
#include <memory>
#include <mutex>
#include <thread>
#include <utility>
#include <vector>

#include "core/Logger.h"

namespace ac::workers {
namespace {

constexpr const char* kModule = "Workers";

// ---- Task queue (one-shot jobs) -------------------------------------------
struct TaskQueue {
    std::mutex mutex;
    std::condition_variable cv;
    std::deque<std::function<void()>> jobs;
    std::thread worker;
    bool stopped = false;
};
// Immortal holder on purpose (same pattern as Logger and StatusWriter): the
// DLL is pinned via PinSelf, so normal Steam ExitProcess runs CRT atexit
// without calling Shutdown(). Destroying a joinable std::thread there would
// invoke std::terminate() and stall Steam exit under Windows Error Reporting.
TaskQueue& Queue() {
    static auto* queue = new TaskQueue();
    return *queue;
}

void RunJob(const std::function<void()>& job, const char* origin) {
    try {
        job();
    } catch (const std::exception& e) {
        AC_LOG_WARN(kModule, "%s job failed: %s", origin, e.what());
    } catch (...) {
        AC_LOG_WARN(kModule, "%s job failed with unknown exception.", origin);
    }
}

void QueueLoop() {
    auto& queue = Queue();
    for (;;) {
        std::function<void()> job;
        {
            std::unique_lock<std::mutex> lock(queue.mutex);
            queue.cv.wait(lock, [&queue] { return queue.stopped || !queue.jobs.empty(); });
            if (queue.jobs.empty()) {
                if (queue.stopped)
                    return;
                continue; // spurious wake
            }
            job = std::move(queue.jobs.front());
            queue.jobs.pop_front();
        }
        RunJob(job, "TaskQueue");
    }
}

void EnsureQueueLocked() {
    auto& queue = Queue();
    if (!queue.worker.joinable()) {
        queue.worker = std::thread(QueueLoop);
        AC_LOG_INFO(kModule, "Task queue worker started.");
    }
}

// ---- Named worker registry -------------------------------------------------
struct WorkerEntry {
    std::string name;
    std::shared_ptr<std::atomic<bool>> stop;
    std::shared_ptr<std::atomic<bool>> done;
    std::thread thread;
};

struct WorkerRegistry {
    std::mutex mutex;
    std::vector<WorkerEntry> workers;
};

// Immortal holder on purpose (same invariant as Queue() above).
WorkerRegistry& Registry() {
    static auto* registry = new WorkerRegistry();
    return *registry;
}

std::atomic<bool> s_shutDown{false};
std::atomic<std::uint64_t> s_startedCount{0};

// Collects finished worker threads WITHOUT joining: the caller joins them
// after releasing Registry().mutex. Joining under the lock would stall every
// other StartWorker/SummaryText while a stuck worker winds down.
std::vector<std::thread> TakeCompletedLocked() {
    auto& workers = Registry().workers;
    std::vector<std::thread> joined;
    for (auto it = workers.begin(); it != workers.end();) {
        if (it->done && it->done->load() && it->thread.joinable()) {
            joined.push_back(std::move(it->thread));
            it = workers.erase(it);
        } else {
            ++it;
        }
    }
    return joined;
}

} // namespace

bool Submit(std::function<void()> job) {
    if (!job || s_shutDown.load())
        return false;
    auto& queue = Queue();
    {
        std::lock_guard<std::mutex> lock(queue.mutex);
        if (queue.stopped)
            return false;
        EnsureQueueLocked();
        queue.jobs.push_back(std::move(job));
    }
    queue.cv.notify_one();
    return true;
}

bool StartWorker(const std::string& name, std::function<void(std::atomic<bool>&)> body, WorkerCompletion* completion) {
    if (completion)
        *completion = {};
    if (!body || s_shutDown.load())
        return false;
    auto stop = std::make_shared<std::atomic<bool>>(false);
    auto done = std::make_shared<std::atomic<bool>>(false);
    auto finished = std::make_shared<std::promise<void>>();
    auto future = finished->get_future().share();
    std::vector<std::thread> reaped;
    bool started = false;
    auto& registry = Registry();
    {
        std::lock_guard<std::mutex> lock(registry.mutex);
        // Shutdown may have won after the optimistic check above.
        if (!s_shutDown.load()) {
            reaped = TakeCompletedLocked();
            registry.workers.push_back(WorkerEntry{name, stop, done, {}});
            WorkerEntry& entry = registry.workers.back();
            // The lambda captures COPIES (name/stop/done): the vector may reallocate
            // on every StartWorker, so no references to elements.
            try {
                entry.thread = std::thread([name, stop, done, finished, body = std::move(body)] {
                    AC_LOG_INFO(kModule, "Worker '%s' started.", name.c_str());
                    try {
                        body(*stop);
                        AC_LOG_INFO(kModule, "Worker '%s' exited.", name.c_str());
                    } catch (const std::exception& e) {
                        AC_LOG_WARN(kModule, "Worker '%s' failed: %s", name.c_str(), e.what());
                    } catch (...) {
                        AC_LOG_WARN(kModule, "Worker '%s' failed with unknown exception.", name.c_str());
                    }
                    // Must ALWAYS be set: when the body throws, a missing done would
                    // leave the entry in the registry forever (never joined by the
                    // reap, SummaryText would report it "running" eternally).
                    done->store(true);
                    finished->set_value();
                });
                started = true;
                if (completion)
                    *completion = std::move(future);
            } catch (const std::exception& e) {
                registry.workers.pop_back(); // no phantom entry on thread-creation failure
                AC_LOG_WARN(kModule, "Worker '%s' failed to start: %s", name.c_str(), e.what());
            } catch (...) {
                registry.workers.pop_back(); // no phantom entry on thread-creation failure
                AC_LOG_WARN(kModule, "Worker '%s' failed to start (unknown exception).", name.c_str());
            }
        }
    }
    // Join outside the registry lock: a stuck worker must not stall other
    // StartWorker/SummaryText calls (same discipline as Shutdown below). Also
    // runs on startup failure so reaped joinable threads never terminate.
    for (auto& t : reaped) {
        if (t.joinable())
            t.join();
    }
    if (!started)
        return false;
    s_startedCount.fetch_add(1);
    AC_LOG_DEBUG(kModule, "Worker '%s' registered.", name.c_str());
    return true;
}

std::string SummaryText() {
    auto& registry = Registry();
    auto& queue = Queue();
    std::size_t registered = 0;
    std::size_t running = 0;
    {
        std::lock_guard<std::mutex> lock(registry.mutex);
        registered = registry.workers.size();
        for (const auto& w : registry.workers) {
            if (w.done && !w.done->load())
                ++running;
        }
    }
    std::size_t queued = 0;
    {
        std::lock_guard<std::mutex> lock(queue.mutex);
        queued = queue.jobs.size();
    }
    return "workers_registered=" + std::to_string(registered) + " running=" + std::to_string(running) +
           " queued_jobs=" + std::to_string(queued) + " total_started=" + std::to_string(s_startedCount.load());
}

void Shutdown() {
    if (s_shutDown.exchange(true))
        return;
    AC_LOG_INFO(kModule, "Shutdown requested (%s).", SummaryText().c_str());
    auto& registry = Registry();
    auto& queue = Queue();

    // 1. Signal every long-lived worker.
    {
        std::lock_guard<std::mutex> lock(registry.mutex);
        for (auto& w : registry.workers)
            w.stop->store(true);
    }

    // 2. Stop accepting queue jobs, then drain the remaining ones so nothing
    //    scheduled before shutdown is silently lost.
    std::deque<std::function<void()>> remaining;
    {
        std::lock_guard<std::mutex> lock(queue.mutex);
        queue.stopped = true;
        remaining = std::move(queue.jobs);
    }
    queue.cv.notify_all();
    if (!remaining.empty()) {
        AC_LOG_INFO(kModule, "Draining %zu pending task-queue job(s).", remaining.size());
    }
    for (const auto& job : remaining)
        RunJob(job, "TaskQueue(drain)");
    {
        std::thread worker;
        {
            std::lock_guard<std::mutex> lock(queue.mutex);
            if (queue.worker.joinable())
                worker = std::move(queue.worker);
        }
        if (worker.joinable())
            worker.join();
    }
    AC_LOG_INFO(kModule, "Task queue stopped.");

    // 3. Join every registered worker.
    for (;;) {
        std::thread thread;
        std::string name;
        {
            std::lock_guard<std::mutex> lock(registry.mutex);
            if (registry.workers.empty())
                break;
            WorkerEntry entry = std::move(registry.workers.back());
            registry.workers.pop_back();
            thread = std::move(entry.thread);
            name = std::move(entry.name);
        }
        if (thread.joinable())
            thread.join();
        AC_LOG_INFO(kModule, "Worker '%s' joined.", name.c_str());
    }
    AC_LOG_INFO(kModule, "All background workers stopped.");
}

} // namespace ac::workers
