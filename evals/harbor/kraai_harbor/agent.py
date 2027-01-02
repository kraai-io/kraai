import json
import shlex
import time
from pathlib import Path, PurePosixPath

from harbor.agents.installed.base import BaseInstalledAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

from kraai_harbor.archive import validate_bundle
from kraai_harbor.metrics import populate_context
from kraai_harbor.proxy import TrialProxy
from kraai_harbor.spec import RunnerSpec

PROGRAMS = PurePosixPath("/installed-agent/programs")


class ProfileAgent(BaseInstalledAgent):
    SUPPORTS_TASK_SKILLS = False

    def __init__(self, *args, spec_path: str, **kwargs):
        if kwargs.get("prompt_template_path") is not None:
            raise ValueError("Public benchmarks must use the original task instruction")
        self.spec = RunnerSpec.load(spec_path)
        super().__init__(*args, version=self.spec.bundle_sha256, **kwargs)
        if self.model_name is not None and self.model_name != self.spec.model:
            raise ValueError("Harbor model and runner spec model must match")
        if self.mcp_servers:
            raise ValueError("Profile adapter does not support task MCP servers")
        if self.skills_dir and not self.SUPPORTS_TASK_SKILLS:
            raise ValueError("Profile adapter does not support task skills")

    @staticmethod
    def name() -> str:
        return "kraai-profile"

    async def install(self, environment: BaseEnvironment) -> None:
        validate_bundle(self.spec.runner_bundle)
        bundle_path = "/installed-agent/kraai-runner.tar"
        await environment.upload_file(self.spec.runner_bundle, bundle_path)
        await self.exec_as_root(
            environment,
            command=f"tar -xf {shlex.quote(bundle_path)} -C / --no-same-owner && rm {shlex.quote(bundle_path)}",
        )
        for name, path in self.spec.programs.items():
            await self.exec_as_root(
                environment,
                command=f"mkdir -p {PROGRAMS} && ln -sfn {shlex.quote(path)} {shlex.quote(str(PROGRAMS / name))}",
            )
        for path in (self.spec.runner_path, *self.spec.programs.values()):
            await self.exec_as_agent(environment, command=f"test -x {shlex.quote(path)}")

    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        controller_dir = self.logs_dir.parent / "kraai-controller"
        proxy = TrialProxy(self.spec.proxy_command, controller_dir)
        started = None
        completed = False
        try:
            ready = await proxy.start()
            remote_config = ""
            if ready.get("provider_config"):
                remote_config = "/installed-agent/providers.toml"
                await self._upload_config_text(
                    environment,
                    content=Path(ready["provider_config"]).read_text(),
                    remote_path=remote_config,
                    filename="providers.toml",
                )
            remote_profiles = None
            if ready.get("agent_profiles"):
                remote_profiles = "/installed-agent/agents.toml"
                await self._upload_config_text(
                    environment,
                    content=Path(ready["agent_profiles"]).read_text(),
                    remote_path=remote_profiles,
                    filename="agents.toml",
                )
            files = self.spec.files(ready["base_url"])
            if files:
                result = await self.exec_as_agent(
                    environment, command='printf %s "$HOME"'
                )
                home = PurePosixPath(result.stdout or "")
                if not home.is_absolute():
                    raise ValueError("The agent user has no absolute home directory")
                for path, content in files.items():
                    remote_path = home / path
                    await self.exec_as_agent(
                        environment,
                        command=f"mkdir -p {shlex.quote(str(remote_path.parent))}",
                    )
                    await self._upload_config_text(
                        environment,
                        content=content,
                        remote_path=str(remote_path),
                        filename=remote_path.name,
                    )
            cwd_result = await self.exec_as_agent(environment, command="pwd -P")
            workspace = cwd_result.stdout.rstrip("\n")
            argv = [
                self.spec.runner_path,
                *self.spec.arguments(
                    instruction,
                    workspace,
                    ready["base_url"],
                    ready.get("provider_id", ""),
                    remote_config,
                ),
            ]
            logs = self.environment_logs_dir
            environment_vars = {
                "LD_PRELOAD": "",
                **self.spec.environment(ready["base_url"], ready["api_key"]),
                **ready["environment"],
            }
            if remote_profiles is not None:
                environment_vars["KRAAI_AGENT_PROFILES"] = remote_profiles
            environment_vars["KRAAI_EVAL_METRICS_PATH"] = str(
                logs / "kraai-metrics.json"
            )
            environment_vars["KRAAI_EVAL_TRANSCRIPT_PATH"] = str(
                logs / "kraai-transcript.jsonl"
            )
            command = (
                f"{shlex.join(argv)} < /dev/null > {shlex.quote(str(logs / 'runner.stdout.jsonl'))} "
                f"2> {shlex.quote(str(logs / 'runner.stderr.log'))}"
            )
            if self.spec.programs:
                command = f'PATH={PROGRAMS}:"$PATH" {command}'
            started = time.monotonic_ns()
            await self.exec_as_agent(environment, command=command, env=environment_vars)
            completed = True
        finally:
            finished = time.monotonic_ns()
            try:
                await proxy.stop()
            finally:
                controller_dir.mkdir(parents=True, exist_ok=True)
                (controller_dir / "runner-metrics.json").write_text(
                    json.dumps(
                        {
                            "schema_version": 1,
                            "harness": self.spec.harness,
                            "model": self.spec.model,
                            "bundle_sha256": self.spec.bundle_sha256,
                            "execution_ms": (finished - started) / 1_000_000
                            if started is not None
                            else None,
                            "wall_clock_reliable": False,
                            "completed": completed,
                        },
                        indent=2,
                    )
                    + "\n"
                )

    def populate_context_post_run(self, context: AgentContext) -> None:
        populate_context(
            self.logs_dir, context, self.logs_dir.parent / "kraai-controller"
        )


class KraaiAgent(ProfileAgent):
    SUPPORTS_TASK_SKILLS = True

    @staticmethod
    def name() -> str:
        return "kraai"

    async def run(
        self, instruction: str, environment: BaseEnvironment, context: AgentContext
    ) -> None:
        output = shlex.quote(str(self.environment_logs_dir / "script-output"))
        await self.exec_as_agent(
            environment,
            command=(
                f'mkdir -p "$HOME/.kraai/data" {output} && '
                f'if [ "$(readlink "$HOME/.kraai/data/script-output")" != {output} ]; then '
                f'ln -sT {output} "$HOME/.kraai/data/script-output"; fi'
            ),
        )
        await super().run(instruction, environment, context)

    async def install(self, environment: BaseEnvironment) -> None:
        await super().install(environment)
        if self.skills_dir:
            source = shlex.quote(self.skills_dir)
            await self.exec_as_agent(
                environment,
                command=(
                    f"test -d {source} && mkdir -p \"$HOME/.agents/skills\" && "
                    f'if [ "$(realpath {source})" != '
                    '"$(realpath "$HOME/.agents/skills")" ]; then '
                    f'cp -R -- {shlex.quote(self.skills_dir + "/.")} '
                    '"$HOME/.agents/skills"; fi'
                ),
            )
