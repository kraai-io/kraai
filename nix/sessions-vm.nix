{
  pkgs,
  kraai-acp,
}:
pkgs.testers.runNixOSTest {
  name = "kraai-shared-sessions";
  nodes.machine = {
    users.users.sessions = {
      isNormalUser = true;
      createHome = true;
      linger = true;
    };
    systemd.user.slices.app-fixture.sliceConfig.TasksMax = 512;
    environment.systemPackages = [pkgs.python3];
    virtualisation.memorySize = 2048;
    virtualisation.cores = 2;
  };
  testScript = ''
    import shlex

    start_all()
    machine.wait_for_unit("multi-user.target")
    uid = machine.succeed("id -u sessions").strip()
    machine.wait_for_unit(f"user@{uid}.service")
    with subtest("shared runtime ownership, disconnect and crash recovery"):
        command = f"export XDG_RUNTIME_DIR=/run/user/{uid}; exec ${pkgs.python3}/bin/python3 -u ${./tests}/shared_sessions.py ${kraai-acp}/bin/kraai-acp"
        machine.succeed("su - sessions -c " + shlex.quote(command), timeout=1800)
  '';
}
