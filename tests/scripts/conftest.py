"""
Defines the `task` fixture, which loads a task script under
`.mise/tasks/` as a module so a case calls its functions in process, where
pytest-subprocess's `fp` fakes every command the script runs, the `workdir`
fixture, which writes a scratch tree and makes it the current directory,
the `scratch` fixture, which makes a directory a git repository isolated
from the session running the suite, the `stand_in` fixture, which writes
a stand-in command first on `PATH`, the `affected` fixture, which runs an
`affected` task in a scratch repository changed since its `origin/main`,
the `delta` fixture, which runs a delta task in a scratch clone against a
stand-in build, and the `git` fixture, which runs `git` in a folder. Each
session writes under a base temporary directory of its own.
"""

from collections.abc import Callable, Mapping
from functools       import partial
from importlib.util  import module_from_spec, spec_from_file_location
from json            import dumps
from os              import environ, pathsep
from pathlib         import Path
from pytest          import (
    Config, ExitCode, MonkeyPatch, Session, StashKey, fixture, hookimpl
)
from shlex      import quote
from shutil     import rmtree
from subprocess import CompletedProcess, run
from sys        import executable
from tempfile   import mkdtemp
from types      import ModuleType

MEMBERS = {
    "corpus"      : {},
    "crate"       : {"harness": "dev", "tools/core": None, "vendor/patched": None},
    "harness"     : {"crate": None},
    "tools/bench" : {},
    "tools/core"  : {},
    "wasm"        : {"crate": None}
}
OWNED = StashKey[Path]()
TASKS = Path(__file__).resolve().parents[2] / ".mise/tasks"


@hookimpl(tryfirst=True)
def pytest_configure(config: Config):
    """
    Points `--basetemp` at a fresh directory under the system temporary
    folder where the command line names none, outside the `pytest-of-<user>`
    root whose older directories each session prunes as it exits.
    """
    if config.option.basetemp is None:
        config.option.basetemp = config.stash[OWNED] = Path(mkdtemp(prefix="pytest-"))


@hookimpl(trylast=True)
def pytest_sessionfinish(exitstatus: int, session: Session):
    """
    Removes the directory `pytest_configure` made once every case passed,
    keeping it after a failure for the failing cases' files.
    """
    if exitstatus == ExitCode.OK and (root := session.config.stash.get(OWNED, None)):
        rmtree(root, ignore_errors=True)


@fixture
def affected(
    scratch  : Callable[[Path], Path],
    stand_in : Callable[..., Path],
    workdir  : Callable[..., Path]
) -> Callable[..., CompletedProcess]:
    """
    Builds stand-in `cargo`, `uv`, and `vitest` commands, each printing the
    command it receives on a line of its own, with `cargo metadata` printing
    a workspace of `MEMBERS` with no test target, each member depending
    on the paths it maps to under the kind each maps to, a path outside
    `MEMBERS` standing for one the workspace excludes, and puts them first
    on `PATH`.

    Returns:
        A function running the `affected` task of `group` with `args` in a
        scratch repository whose `origin/main` tracks each path in
        `tracked`, after `changed` is changed in the way `how` names.
    """
    metadata = dumps(
        {
            "packages"       : [
                {
                    "dependencies"  : [
                        {"kind": kind, "path": f"/workspace/{needed}"}
                        for needed, kind in needs.items()
                    ],
                    "manifest_path" : f"/workspace/{member}/Cargo.toml",
                    "name"          : f"prose_{Path(member).name}",
                    "targets"       : []
                }
                for member, needs in MEMBERS.items()
            ],
            "workspace_root" : "/workspace"
        }
    )
    cargo = stand_in(
        "cargo",
        f'[ "$1" = metadata ] && exec echo {quote(metadata)}\n'
        'echo "${0##*/} $*"\n'
    )
    for name in ("mise", "uv", "vitest"):
        (cargo.parent / name).symlink_to(cargo)
    write = partial(workdir, root="repo")

    def run_task(
        changed   : str,
        how       : str,
        *args     : str,
        group     : str,
        alongside : tuple[str, ...] = (),
        copied    : tuple[str, ...] = (),
        main      : bool            = True,
        reading   : tuple[str, ...] = (),
        tracked   : tuple[str, ...] = (),
        upstream  : tuple[str, ...] = ()
    ) -> CompletedProcess:
        """
        Commits the scratch repository, each path in `copied` holding this
        checkout's own text and each path in `reading` naming `changed` in
        its text, adds each path in `upstream` on `origin/main` after the
        branch point, changes `changed` and each path in `alongside` in the
        way `how` names, and runs the task, leaving out `origin/main` where
        `main` is `False`.

        Args:
            how: One of `committed`, `deleted`, `edited`, `ignored`,
                 `renamed`, or `untracked`.

        Returns:
            The finished run, its output captured as text.
        """
        changes = {changed, *alongside}
        repo    = scratch(
            write(
                dict.fromkeys(("seed", *changes, *tracked), "x = 1\n")
                | dict.fromkeys(reading, f'ROOT / "{changed}"\n')
                | {name: (TASKS.parents[1] / name).read_text() for name in copied}
            )
        )
        git = partial(run, check=True, cwd=repo)
        if how in {"ignored", "untracked"}:
            git(["git", "rm", "--cached", "-q", *changes])
        if how == "ignored":
            write({".git/info/exclude": "\n".join(changes)})
        git(["git", "commit", "-qm", "main"])
        if upstream:
            git(["git", "switch", "-q", "-c", "upstream"])
            write(dict.fromkeys(upstream, "x = 1\n"))
            git(["git", "add", "."])
            git(["git", "commit", "-qm", "upstream"])
        if main:
            git(["git", "update-ref", "refs/remotes/origin/main", "HEAD"])
        if upstream:
            git(["git", "switch", "-q", "-"])
        for file in changes:
            if how == "deleted":
                (repo / file).unlink()
            elif how == "renamed":
                git(["git", "mv", file, f"{file}-renamed"])
            else:
                write({file: "x = 2\n"})
        if how in {"committed", "renamed"}:
            git(["git", "commit", "-qam", "change"])

        return git(
            [TASKS / group / "affected", *args],
            capture_output = True,
            check          = False,
            text           = True
        )

    return run_task


@fixture
def delta(
    monkeypatch : MonkeyPatch,
    scratch     : Callable[[Path], Path],
    stand_in    : Callable[..., Path],
    tmp_path    : Path,
    workdir     : Callable[..., Path]
) -> Callable[..., CompletedProcess]:
    """
    Clones a scratch repository into `clone`, alone beside its upstream,
    on a `feature` branch whose formatter writes a module of the corpus
    as `head` where `main` writes it as `main`. A stand-in `cargo` builds
    the formatter of the tree it runs in, counts any binary already in
    the target directory as built, and builds a `delta` binary reporting
    the files whose formatting differs and a `record` binary running the
    stand-in `record` command, which reduces a stream as the real one does,
    beside stand-in `mise` and `python` commands.

    Returns:
        A function running the task at `name` in the clone with `args` under
        the environment variables in `variables`, which returns the finished
        run, its output captured as text.
    """
    clone, corpus, upstream = (
        tmp_path / name for name in ("clone", "corpus", "upstream")
    )
    for name in [name for name in environ if name.startswith(("CARGO_", "PROSE_"))]:
        monkeypatch.delenv(name)
    for name, value in {
        "MISE_PROJECT_ROOT"  : clone,
        "PROSE_DELTA_WIDTHS" : "88",
        "RUNNER_TEMP"        : tmp_path,
        "TMPDIR"             : tmp_path
    }.items():
        monkeypatch.setenv(name, str(value))
    stand_in(
        "cargo",
        'set -- $(echo "$*" | sed "s/ -p prose_unify//")\n'
        'probe="build --locked -p prose -p prose_corpus"\n'
        'binary="${CARGO_TARGET_DIR:-$PWD/target}/probe/${8}"\n'
        'case "$*" in\n'
        '  "$probe --bin prose --message-format json-render-diagnostics'
        ' --profile profiling")\n'
        '    mkdir -p "${binary%/*}"\n'
        '    [ -e "$binary" ] || install -m 755 crate/src/formatter "$binary"\n'
        "    ;;\n"
        '  "$probe --bin delta --message-format json-render-diagnostics'
        ' --profile probe --quiet")\n'
        '    mkdir -p "${binary%/*}"\n'
        '    printf \'#!/bin/sh\\ngit -C "$1" diff-tree -r --name-only'
        ' "$(cat "$1/.git/base-$2")" "$(cat "$1/.git/head-$2")"\\n\' > "$binary"\n'
        '    chmod 755 "$binary"\n'
        "    ;;\n"
        '  "$probe --bin record --message-format json-render-diagnostics'
        ' --profile probe --quiet")\n'
        '    mkdir -p "${binary%/*}"\n'
        '    printf \'#!/bin/sh\\nexec record "$1"\\n\' > "$binary"\n'
        '    chmod 755 "$binary"\n'
        "    ;;\n"
        '  "$probe --bins --profile probe --quiet") exit ;;\n'
        '  *) echo "unexpected: $*" >&2; exit 1 ;;\n'
        "esac\n"
        'printf \'{"executable":"%s","target":{"name":"%s"}}\' "$binary" "${8}"\n'
    )
    stand_in(
        "mise",
        'case "$*" in\n'
        '  "-C $RUNNER_TEMP/parent install") ;;\n'
        f'  "run rust:bake") exec {quote(str(TASKS / "rust/bake"))} ;;\n'
        '  *) echo "unexpected: $*" >&2; exit 1 ;;\n'
        "esac\n"
    )
    stand_in(
        "python",
        'case "$2" in\n'
        f"  *sysconfig*) echo {quote(str(corpus))} ;;\n"
        "  *sys.version_info*) echo 3.15 ;;\n"
        f'  *tomllib* | *files_visited*) exec {quote(executable)} "$@" ;;\n'
        '  *) echo "unexpected: $*" >&2; exit 1 ;;\n'
        "esac\n"
    )
    stand_in(
        "record",
        'exec jq -Rr --arg prefix "$1" \'\n'
        "  . as $text | fromjson\n"
        '  | if .kind == "summary" then\n'
        "      select(.schema_version == 1) | $text\n"
        "    else\n"
        "      {code, filename: (.filename | ltrimstr($prefix))} | tojson\n"
        "    end\n"
        "'\n"
    )

    def formatter(value: str) -> str:
        """
        Renders a formatter that records its extraction path, writes the
        top-level module as `value`, and prints that module's one diagnostic
        ahead of the summary counting it.
        """
        return (
            '#!/bin/sh\necho "$5" >> "$RUNNER_TEMP/format-paths"\n'
            f'echo "x = \'{value}\'" > "$5/module.py"\n'
            'echo \'{"kind":"diagnostic","code":"align-equals",'
            '"filename":"\'"$5"\'/module.py"}\'\n'
            'echo \'{"diagnostics_total":1,"files_visited":1,"kind":"summary",'
            '"rules_fired":{"align-equals":1},"schema_version":1}\'\n'
        )

    workdir(
        {
            "corpus/module.py"             : "x = ''\n",
            "corpus/pkg/inner.py"          : "x = ''\n",
            "corpus/pkg/outer.py"          : "x = ''\n",
            "upstream/Cargo.toml"          : "[profile.profiling]\n",
            "upstream/crate/src/formatter" : formatter("main")
        }
    )
    for root, *command in (
        (scratch(upstream), "commit", "-qm", "main"),
        (upstream, "branch", "-M", "main"),
        (tmp_path, "clone", "-q", upstream.as_uri(), clone),
        (clone, "switch", "-c", "feature", "-q")
    ):
        run(["git", *command], check=True, cwd=root)
    workdir({"clone/crate/src/formatter": formatter("head")})
    run(["git", "commit", "-qam", "head"], check=True, cwd=clone)
    (clone / ".mise").symlink_to(TASKS.parent)

    def run_task(name: str, *args: str, **variables: str) -> CompletedProcess:
        """
        Runs `.mise/tasks/<name>` in the clone.

        Returns:
            The finished run, its output captured as text.
        """
        return run(
            [TASKS / name, *args],
            capture_output = True,
            cwd            = clone,
            env            = {**environ, **variables},
            text           = True
        )

    return run_task


@fixture
def git() -> Callable[..., str]:
    """
    Builds a runner of `git` in a folder, raising where the command fails.

    Returns:
        A function running `git` with `args` in `root`, writing `stdin` to it
        where one is given, and returning what the command printed.
    """

    def run_git(root: Path, *args: str, stdin: str | None = None) -> str:
        """
        Runs `git` with `args` in `root`.
        """
        return run(
            ["git", *args],
            capture_output = True,
            check          = True,
            cwd            = root,
            input          = stdin,
            text           = True
        ).stdout

    return run_git


@fixture
def scratch(monkeypatch: MonkeyPatch) -> Callable[[Path], Path]:
    """
    Builds an environment where git reads neither the configuration nor the
    `GIT_` variables of the session running the suite, and commits under a
    fixed author and committer.

    Returns:
        A function running `git init` in `root` and staging every file
        under it, which returns `root`.
    """
    for name in [name for name in environ if name.startswith("GIT_")]:
        monkeypatch.delenv(name)
    for name, value in {
        "GIT_AUTHOR_EMAIL"    : "author@example.com",
        "GIT_AUTHOR_NAME"     : "author",
        "GIT_COMMITTER_EMAIL" : "author@example.com",
        "GIT_COMMITTER_NAME"  : "author",
        "GIT_CONFIG_GLOBAL"   : "/dev/null",
        "GIT_CONFIG_NOSYSTEM" : "1"
    }.items():
        monkeypatch.setenv(name, value)

    def init(root: Path) -> Path:
        """
        Makes `root` a git repository tracking every file under it.
        """
        for command in (["init", "-q"], ["add", "."]):
            run(["git", *command], check=True, cwd=root)
        return root

    return init


@fixture
def stand_in(monkeypatch: MonkeyPatch, tmp_path: Path) -> Callable[..., Path]:
    """
    Builds a writer of stand-in commands under the case's `bin` directory,
    which it puts first on `PATH` beside a `MISE_PROJECT_ROOT` naming the
    checkout a task runs from.

    Returns:
        A function writing `script` as the executable `name` and
        returning its path, where the default `script` prints each argument
        it receives on a line of its own.
    """
    (folder := tmp_path / "bin").mkdir()
    monkeypatch.setenv("MISE_PROJECT_ROOT", str(TASKS.parents[1]))
    monkeypatch.setenv("PATH", str(folder), prepend=pathsep)

    def write(name: str, script: str = "printf '%s\\n' \"$@\"\n") -> Path:
        """
        Writes `script` under a `sh` shebang as the executable `name`.
        """
        (command := folder / name).write_text(f"#!/bin/sh\n{script}", encoding="utf-8")
        command.chmod(0o755)
        return command

    return write


@fixture(scope="session")
def task() -> Callable[[str], ModuleType]:
    """
    Builds a loader for the task scripts under `.mise/tasks/`.

    Returns:
        A function loading the task script at `<group>/<name>.py`.
    """
    def load(name: str) -> ModuleType:
        """
        Executes the script `name` as a module, without running its
        `__main__` block.

        Returns:
            The module the script defines.
        """
        spec   = spec_from_file_location(name.replace("/", "_"), TASKS / f"{name}.py")
        module = module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    return load


@fixture
def workdir(monkeypatch: MonkeyPatch, tmp_path: Path) -> Callable[..., Path]:
    """
    Builds a writer of scratch trees under the case's temporary directory.

    Returns:
        A function writing each file a mapping names into the scratch tree
        at `root`, the temporary directory itself by default, and making
        that tree the current directory, which it returns.
    """
    def write(files: Mapping[str, str], root: str = "") -> Path:
        """
        Writes the text of each file in `files` at its path under the tree,
        making every parent directory the path names.
        """
        tree = tmp_path / root
        for name, text in files.items():
            (target := tree / name).parent.mkdir(exist_ok=True, parents=True)
            target.write_text(text, encoding="utf-8")
        monkeypatch.chdir(tree)
        return tree

    return write
