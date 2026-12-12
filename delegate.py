import asyncio
import time
from uuid import uuid4

from acp import Agent, Rejected
from records import Records, fingerprint, resume_error, unresolved
from progress import Progress
from storage import directory


def check_model(model, entry):
    if not model:
        return "unverified"
    choices = model if isinstance(model, tuple) else (model,)
    return "matched" if entry["model"] in choices else "mismatch"


async def exchange(agent, entry, job, row, old, history, save):
    if not old:
        row.update(status="running", time=time.time())
        save(row)
    elif not history:
        save(old | {"attempt": dict(row, time=time.time())})
    await agent.start(row["cwd"])
    if old and not agent.capabilities.get("loadSession"):
        return dict(status="load_unsupported")
    try:
        await agent.open(row["cwd"], old.get("session"))
    except Rejected:
        return dict(status="load_failed" if old else "session_failed")
    if history:
        return dict(status="loaded", messages=agent.messages, work_status=old["status"])
    require_confirmation = False
    if old and old["model"] != entry["model"]:
        require_confirmation = check_model(agent.model, entry) == "mismatch"
        try:
            await agent.switch(entry["model"])
        except Rejected:
            return dict(status="model_switch_failed")
    check = row["model_check"] = check_model(agent.model, entry)
    if check == "mismatch" or (check == "unverified" and
                               (require_confirmation or not entry.get("allow_unverified"))):
        return dict(status="model_" + check)
    row.update(session=agent.session, status="running", time=time.time())
    save(row)
    return await agent.prompt(job["prompt"])


async def finish(cleanup):
    task = asyncio.create_task(cleanup)
    while not task.done():
        try:
            await asyncio.shield(task)
        except asyncio.CancelledError:
            continue
    return task.result()


async def run(agent, entry, job, row, old, history, save):
    loop = asyncio.get_running_loop()
    state = Progress(loop.time(), agent.profile["idle"], agent.profile["total"])
    timer = asyncio.timeout_at(state.limit()[0])
    agent.prompt_deadline = timer.when()

    def observe(kind, event):
        handle = state.permission if kind == "permission" else state.update
        change = handle(loop.time(), event)
        if change:
            timer.reschedule(state.limit()[0])
            agent.prompt_deadline = timer.when()
            row["progress"] = dict(change, time=time.time())
            if agent.prompt_sent:
                save(row)
            elif not history:
                save(old | {"attempt": dict(row, status="starting", time=time.time())})

    agent.observe = observe
    try:
        async with timer:
            result = await exchange(agent, entry, job, row, old, history, save)
    except (TimeoutError, asyncio.CancelledError) as exc:
        reason = state.limit()[1] if isinstance(exc, TimeoutError) else "disconnected"
        stopped = await finish(agent.cancel())
        row.update(reason=reason, stopped=stopped)
        result = dict(status="cancelled" if stopped else "unknown")
    except Rejected:
        result = dict(status="agent_error")
    except Exception:
        result = dict(status="unknown" if agent.process else "launch_failed")
    try:
        if not history:
            if "reason" in result:
                row["reason"] = result["reason"]
            row.update(status=result["status"], time=time.time())
            if old and not agent.prompt_sent:
                save(old | {"attempt": row})
            else:
                save(row)
        return row | result
    finally:
        await finish(agent.close())


async def worker(store, agents, request, job, history):
    key = job.get("id") or uuid4().hex
    row = dict(request, id=key, name=job.get("name"), status="starting")
    try:
        with store.claim(key):
            old = store.recover_locked(key) if "id" in job else {}
            if old:
                row["name"] = old["name"]
                if job.get("name", old["name"]) != old["name"]:
                    return row | dict(status="name_changed")
            elif "model" in job or "continue_unknown" in job:
                return row | dict(status="invalid_arguments")
            entry = agents.get(row["name"])
            selected = job.get("profile", old.get("profile"))
            if not entry or selected not in entry["profiles"]:
                return row | dict(status="not_registered")
            profile = entry["profiles"][selected]
            if old:
                checks = job
                if history:
                    checks = dict(job, continue_unknown=True, model=entry["model"])
                error = resume_error(old, checks, row["cwd"], entry, profile)
                if error:
                    work = unresolved(old) or old
                    return row | dict(status=error, progress=work.get("progress"))
            row.update(agent=entry["agent"], history=profile["history"], model=entry["model"],
                       fingerprint=fingerprint(profile, entry), profile=selected)
            return await run(Agent(profile), entry, job, row, old, history, store.write)
    except BlockingIOError:
        return row | dict(status="busy")
    except (FileNotFoundError, ValueError):
        return row | dict(status="not_found")
    except Exception:
        return row | dict(status="storage_error")


async def delegate(agents, cwd, subject, jobs, history=False):
    try:
        cwd = directory(cwd)
    except OSError:
        return [{"status": "invalid_workdir"} for _ in jobs]
    request = dict(cwd=cwd, batch=uuid4().hex, subject=subject)
    store = Records()
    store.list(cwd)
    return await asyncio.gather(*(worker(store, agents, request, job, history) for job in jobs))
