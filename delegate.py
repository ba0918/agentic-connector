import asyncio

from acp import Agent, Rejected
from storage import directory


def check_model(model, entry):
    if not model:
        return "unverified"
    return "matched" if model == entry["model"] else "mismatch"


async def run(entry, profile, cwd, job, row):
    agent = Agent(profile)
    try:
        await agent.start(cwd)
        await agent.open(cwd)
        check = row["model_check"] = check_model(agent.model, entry)
        if check == "mismatch" or (check == "unverified" and not entry.get("allow_unverified")):
            return dict(status="model_" + check)
        return await agent.prompt(job["prompt"])
    except Rejected:
        return dict(status="agent_error")
    except Exception:
        return dict(status="unknown" if agent.process else "launch_failed")
    finally:
        await agent.close()


async def worker(agents, cwd, job):
    row = {"name": job["name"]}
    entry = agents.get(job["name"])
    if not entry or job["profile"] not in entry["profiles"]:
        return row | {"status": "not_registered"}
    profile = entry["profiles"][job["profile"]]
    try:
        result = await run(entry, profile, cwd, job, row)
        return row | result
    except Exception:
        return row | {"status": "unknown"}


async def delegate(agents, cwd, subject, jobs):
    try:
        cwd = directory(cwd)
    except OSError:
        return {"error": "invalid_workdir"}
    return await asyncio.gather(*(worker(agents, cwd, job) for job in jobs))
