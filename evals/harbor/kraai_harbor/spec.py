import hashlib
import json
import re
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath


@dataclass(frozen=True)
class RunnerSpec:
    harness: str
    runner_bundle: Path
    runner_path: str
    runner_args: tuple[str, ...]
    runner_files: dict[str, str]
    runner_env: dict[str, str]
    model: str
    proxy_command: tuple[str, ...]
    bundle_sha256: str
    programs: dict[str, str] = field(default_factory=dict)

    @classmethod
    def load(cls, path: str | Path) -> "RunnerSpec":
        data = json.loads(Path(path).read_text())
        expected = {"schema_version", *cls.__dataclass_fields__}
        if not isinstance(data, dict) or set(data) - expected:
            raise ValueError("Runner spec must be an object with known fields")
        if data.pop("schema_version", None) != 1:
            raise ValueError("Unsupported runner spec schema version")
        for key in ("harness", "runner_path", "model", "bundle_sha256"):
            if not isinstance(data.get(key), str) or not data[key] or "\0" in data[key]:
                raise ValueError(f"Runner spec requires a nonempty {key}")
        for key in ("runner_args", "proxy_command"):
            if not isinstance(data.get(key), list) or any(
                not isinstance(item, str) or "\0" in item for item in data[key]
            ):
                raise ValueError(f"Runner spec requires a string list for {key}")
            data[key] = tuple(data[key])
        files = data.get("runner_files")
        if not isinstance(files, dict) or any(
            not isinstance(path, str)
            or not isinstance(contents, str)
            or "\0" in contents
            or not valid_home_path(path)
            for path, contents in files.items()
        ):
            raise ValueError(
                "Runner files must map relative home paths to text without null bytes"
            )
        env = data.get("runner_env")
        if not isinstance(env, dict) or any(
            not isinstance(name, str)
            or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name)
            or not isinstance(value, str)
            or "\0" in value
            for name, value in env.items()
        ):
            raise ValueError(
                "Runner env must map environment variable names to text without null bytes"
            )
        if not any("{prompt}" in arg for arg in data["runner_args"]):
            raise ValueError("Runner arguments must include {prompt}")
        if (
            not data["proxy_command"]
            or not Path(data["proxy_command"][0]).is_absolute()
        ):
            raise ValueError("Proxy command must name an absolute host executable")
        if not re.fullmatch(r"[a-f0-9]{64}", data["bundle_sha256"]):
            raise ValueError("Runner bundle requires a SHA-256 digest")
        programs = data.get("programs", {})
        if not isinstance(programs, dict) or any(
            not valid_home_path(name) or "/" in name or not isinstance(path, str)
            for name, path in programs.items()
        ):
            raise ValueError("Programs must map file names to paths")
        for path in (data["runner_path"], *programs.values()):
            require_bundled(PurePosixPath(path))
        data["runner_bundle"] = Path(data["runner_bundle"]).resolve(strict=True)
        with data["runner_bundle"].open("rb") as bundle:
            if (
                hashlib.file_digest(bundle, "sha256").hexdigest()
                != data["bundle_sha256"]
            ):
                raise ValueError("Runner bundle SHA-256 does not match the spec")
        return cls(**data)

    def arguments(
        self,
        instruction: str,
        workspace: str,
        base_url: str,
        provider_id: str,
        provider_config: str,
    ) -> list[str]:
        replacements = {
            "prompt": instruction,
            "model": self.model,
            "workspace": workspace,
            "base_url": base_url,
            "provider_id": provider_id,
            "provider_config": provider_config,
        }
        pattern = re.compile(
            r"\{(prompt|model|workspace|base_url|provider_id|provider_config)\}"
        )
        return [
            pattern.sub(lambda match: replacements[match[1]], arg)
            for arg in self.runner_args
        ]

    def environment(self, base_url: str, api_key: str) -> dict[str, str]:
        replacements = {"base_url": base_url, "api_key": api_key}
        pattern = re.compile(r"\{(base_url|api_key)\}")
        return {
            name: pattern.sub(lambda match: replacements[match[1]], value)
            for name, value in self.runner_env.items()
        }

    def files(self, base_url: str) -> dict[str, str]:
        return {
            path: contents.replace("{base_url}", base_url)
            for path, contents in self.runner_files.items()
        }


def require_bundled(path: PurePosixPath) -> None:
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("Runner path must be absolute without parent traversal")
    if not (
        path.is_relative_to("/nix/store")
        or path.is_relative_to("/installed-agent/bin")
    ):
        raise ValueError("Runner must be in the installed bundle")


def valid_home_path(path: str) -> bool:
    return (
        bool(path)
        and "\0" not in path
        and "\\" not in path
        and all(part not in ("", ".", "..") for part in path.split("/"))
    )
