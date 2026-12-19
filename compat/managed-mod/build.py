"""Apply the adapter to an isolated copy of the pinned author source and compile."""
import argparse
import hashlib
import re
import shutil
import struct
import subprocess
import xml.etree.ElementTree as ET
from pathlib import Path

PATCH_BLOBS = {
    "mod/Program.cs": "52979564188cebd6960868ec6330aa41466802ee",
    "mod/MsgUI.cs": "860e3f4171b47de3e562be4911d7e9af50191329",
    "mod/ModLoader/LogicUpdater.cs": "0f50a0f0ef4350dab13bc2e8dab5175bc0f257eb",
    "Logic/A_MainTips.cs": "2af1e816faf916a40dd2429be4644591f0334f17",
    "Logic/Entry.cs": "640d55b720817bc1458735aad3085910ad967743",
}


def blob(data):
    return hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()


def replace(text, old, new):
    if text.count(old) != 1:
        raise ValueError("Pinned source anchor does not match exactly once: " + old)
    return text.replace(old, new)


def guard(text, pattern, value):
    matches = list(re.finditer(pattern, text))
    if len(matches) != 1:
        raise ValueError("Pinned updater method was not found: " + pattern)
    at = matches[0].end()
    return text[:at] + "\n            " + value + text[at:]


def patch_program(text):
    text = replace(text, "LogicUpdater.Instance.Initialize();",
        """if (Ofsf.ManagedMod.ManagedHost.Requested) Ofsf.ManagedMod.ManagedHost.Initialize();
        else LogicUpdater.Instance.Initialize();""")
    text = replace(text, "                MsgUI.i.OnUpdate();",
                   "                if (!Ofsf.ManagedMod.ManagedHost.Requested) MsgUI.i.OnUpdate();")
    text = replace(text, "LogicUpdater.Instance.Tick();",
        """if (!Ofsf.ManagedMod.ManagedHost.Requested) LogicUpdater.Instance.Tick();
        else
        {
            Ofsf.ManagedMod.ManagedHost.Tick(MsgUI.i.Log);
            MsgUI.i.OnUpdate();
        }""")
    return replace(text, "try { LogicLoader.Instance.UnloadAll(); }",
        """Ofsf.ManagedMod.ManagedHost.Close();
        try { LogicLoader.Instance.UnloadAll(); }""")


def patch_updater(text):
    text = guard(text, r"public void LoadLocalCache\(\)\s*\{",
                 "if (Ofsf.ManagedMod.ManagedHost.Requested) return;")
    text = guard(text, r"public async Task CheckAndUpdateAllAsync\(\)\s*\{",
                 """if (Ofsf.ManagedMod.ManagedHost.Requested)
            {
                Ofsf.ManagedMod.ManagedHost.UpdateUnavailable();
                return;
            }""")
    text = guard(text, r"public async Task<bool> CheckSingleModuleAsync\(string moduleId\)\s*\{",
                 """if (Ofsf.ManagedMod.ManagedHost.Requested)
            {
                Ofsf.ManagedMod.ManagedHost.UpdateUnavailable();
                return false;
            }""")
    text = guard(text, r"private bool SaveToCache\([^)]*\)\s*\{",
                 "if (Ofsf.ManagedMod.ManagedHost.Requested) return false;")
    text = guard(text, r"private void RepairCachedMetadata\([^)]*\)\s*\{",
                 "if (Ofsf.ManagedMod.ManagedHost.Requested) return;")
    return guard(text, r"private async Task<byte\[\]> FetchTcpAsync\([^)]*\)\s*\{",
                 'if (Ofsf.ManagedMod.ManagedHost.Requested) throw new InvalidOperationException("Launcher-managed release.");')


def patch_console(text):
    text = replace(text, "private bool _consoleVisible;",
        "private bool _consoleVisible;\n    private bool _managedComposition;")
    text = replace(text, "UpdateConsoleDrag();",
        """if (Ofsf.ManagedMod.ManagedHost.Requested)
            _managedComposition = !string.IsNullOrEmpty(Input.compositionString);
        UpdateConsoleDrag();""")
    return replace(text, "if (string.IsNullOrWhiteSpace(inputStr)) return;",
        """if (string.IsNullOrWhiteSpace(inputStr)) return;
        if (Ofsf.ManagedMod.ManagedHost.Requested)
        {
            bool submit = Input.GetKeyDown(KeyCode.Return) || Input.GetKeyDown(KeyCode.KeypadEnter);
            if (!submit || !_consoleVisible || _inputField.wasCanceled || _managedComposition
                || !string.IsNullOrEmpty(Input.compositionString) || Input.GetMouseButtonDown(0))
                return;
            if (Ofsf.ManagedMod.ManagedHost.TryCommand(inputStr))
            {
                _inputField.text = string.Empty;
                _inputField.ActivateInputField();
                return;
            }
        }""")


def patch_tips(text):
    text = replace(text, "if (Input.GetKeyDown(KeyCode.Alpha9) && a)",
                   "if (!Ofsf.ManagedMod.ManagedHost.Requested && Input.GetKeyDown(KeyCode.Alpha9) && a)")
    if text.count("AIControlServer.Start(8080);") != 2:
        raise ValueError("Pinned author local automation startup was not found.")
    return text.replace("AIControlServer.Start(8080);",
                        "if (!Ofsf.ManagedMod.ManagedHost.Requested) AIControlServer.Start(8080);")


def patch_entry(text):
    text = replace(text, "Logic.Network.AI.DeepSeekModule.Start();",
                   "if (!Ofsf.ManagedMod.ManagedHost.Requested) Logic.Network.AI.DeepSeekModule.Start();")
    return replace(text, '["api-start"] = () => AIControlServer.Start(8080),',
                   '["api-start"] = () => { if (!Ofsf.ManagedMod.ManagedHost.Requested) AIControlServer.Start(8080); },')


PATCHES = {
    "mod/Program.cs": patch_program,
    "mod/MsgUI.cs": patch_console,
    "mod/ModLoader/LogicUpdater.cs": patch_updater,
    "Logic/A_MainTips.cs": patch_tips,
    "Logic/Entry.cs": patch_entry,
}


def assemblies(folder):
    """Read PE headers to distinguish runtime managed DLLs from native DLLs."""
    for path in sorted(folder.glob("*.dll")):
        with path.open("rb") as stream:
            first = stream.read(64)
            if first[:2] != b"MZ":
                continue
            stream.seek(struct.unpack_from("<I", first, 60)[0])
            second = stream.read(256)
            kind = struct.unpack_from("<H", second, 24)[0]
            entry = 24 + (112 if kind == 0x20B else 96) + 14 * 8
            if second[:4] == b"PE\0\0" and struct.unpack_from("<I", second, entry)[0]:
                yield path


def project_sources(project):
    doc = ET.parse(project).getroot()
    files = set(project.parent.rglob("*.cs"))
    for include in doc.findall("./ItemGroup/Compile"):
        files.update(project.parent.glob(include.get("Include").replace(chr(92), "/")))
        if excluded := include.get("Exclude"):
            for pattern in excluded.split(";"):
                files.difference_update(project.parent.glob(pattern.replace(chr(92), "/")))
    return sorted(files)


def compile_project(dotnet, csc, work, framework, reference_dirs, project, output, extra=(), version="",
                    revision="1ff9d52079f7e4d09253357721612262a5aa1af9"):
    doc = ET.parse(project).getroot()
    props = doc.find("PropertyGroup")
    sources = project_sources(project)
    references = [f'-r:"{path}"' for path in framework]
    for item in doc.findall("./ItemGroup/Reference"):
        name = item.get("Include").split(",")[0] + ".dll"
        path = next((folder / name for folder in reference_dirs if (folder / name).is_file()), None)
        if path is None:
            raise FileNotFoundError(f"Missing {name} required by {project.name}")
        aliases = item.findtext("Aliases")
        if aliases:
            references.extend(f'-r:{alias.strip()}="{path}"' for alias in aliases.split(","))
        else:
            references.append(f'-r:"{path}"')
    references.extend(f'-r:"{path}"' for path in extra)
    generated = work / f"{project.stem}.generated.cs"
    usings = ("System", "System.Collections.Generic", "System.IO", "System.Linq",
              "System.Net.Http", "System.Threading", "System.Threading.Tasks")
    emit = [f"global using {name};" for name in usings] if props.findtext("ImplicitUsings") == "enable" else []
    emit.append('[assembly: System.Runtime.Versioning.TargetFrameworkAttribute(".NETCoreApp,Version=v6.0")]')
    if version:
        emit.extend((f'[assembly: System.Reflection.AssemblyVersionAttribute("{version}.0")]',
            f'[assembly: System.Reflection.AssemblyInformationalVersionAttribute("{version}+{revision}.ofsf-managed")]'))
    generated.write_text("\n".join(emit) + "\n", encoding="utf-8")
    defines = ["TRACE", "NET6_0", "NET6_0_OR_GREATER", "NETCOREAPP"]
    defines.extend(name for name in (props.findtext("DefineConstants") or "").split(";")
                   if re.fullmatch(r"[A-Za-z_]\w*", name))
    options = ["-nologo", "-target:library", "-nostdlib+", "-platform:x64", "-unsafe+", "-optimize+", "-deterministic+",
               "-langversion:latest", "-define:" + ",".join(defines),
               "-nullable:" + (props.findtext("Nullable") or "disable"),
               '-warn:0', f'-pathmap:"{work}=/_/ofsf-managed"', f'-out:"{output}"']
    response = work / f"{project.stem}.rsp"
    response.write_text("\n".join(options + references + [f'"{file}"' for file in sources + [generated]]), encoding="utf-8")
    subprocess.run([dotnet, str(csc), "@" + str(response)], check=True)
    print(f"{output} {hashlib.sha256(output.read_bytes()).hexdigest()}")


def build(args):
    origin = args.upstream_source.resolve(strict=True)
    work = args.work_directory.resolve()
    if work.exists() or work.is_relative_to(origin):
        raise ValueError("Use a fresh isolated work directory outside the author source.")
    for relative, sha in PATCH_BLOBS.items():
        if blob((origin / relative).read_bytes()) != sha:
            raise ValueError(f"{relative} differs from the pinned author source.")
    runtime = args.net6_runtime.resolve(strict=True)
    if not runtime.name.startswith("6.0.") or not (runtime / "System.Net.WebSockets.Client.dll").is_file():
        raise ValueError("Supply the installed .NET 6 runtime assembly directory.")
    csc = args.csc.resolve(strict=True)
    source = work / "src"
    output = work / "release"
    for part in ("mod", "Logic", "build", "服务器/Chat.Client", "服务器/Chat.Protocol"):
        shutil.copytree(origin / part, source / part, ignore=shutil.ignore_patterns("bin", "obj", "GameMods"))
    for relative, edit in PATCHES.items():
        file = source / relative
        file.write_text(edit(file.read_text(encoding="utf-8-sig")), encoding="utf-8", newline="\n")
    for name in ("ManagedHost", "ManagedRelease", "PlayerProtocol", "PlayerSession", "LauncherRoleControl"):
        shutil.copyfile(Path(__file__).with_name(name + ".cs"), source / "mod" / (name + ".cs"))
    for directory in ("Mods", "ManagedModules", "UserLibs"):
        (output / directory).mkdir(parents=True)
    framework = list(assemblies(runtime))
    interop = args.il2cpp_assemblies.resolve(strict=True)
    melon = args.melon_net6.resolve(strict=True)
    references = (interop, melon, output / "UserLibs")
    chat = output / "UserLibs/Chat.Client.dll"
    host = output / "Mods/mod.dll"
    compile_project(args.dotnet, csc, work, framework, references, source / "服务器/Chat.Client/Chat.Client.csproj", chat, version="1.0.0")
    compile_project(args.dotnet, csc, work, framework, references, source / "mod/mod.csproj", host, version="1.0.0")
    compile_project(args.dotnet, csc, work, framework, references, source / "Logic/Logic.csproj",
                    output / "ManagedModules/Logic.dll", extra=(host,), version="1.0.8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("upstream-source", "work-directory", "il2cpp-assemblies", "melon-net6", "net6-runtime", "csc"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--dotnet", default="dotnet")
    build(parser.parse_args())






