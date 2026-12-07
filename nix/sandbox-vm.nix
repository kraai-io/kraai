{
  pkgs,
  sandboxTests,
}:
pkgs.testers.runNixOSTest {
  name = "kraai-sandbox";
  nodes.machine = {
    users.users.sandbox = {
      isNormalUser = true;
      createHome = true;
    };
    environment.systemPackages = [pkgs.bubblewrap];
    virtualisation.memorySize = 2048;
    virtualisation.cores = 2;
  };
  testScript = ''
    import re
    import shlex

    start_all()
    machine.wait_for_unit("multi-user.target")

    capabilities = "${sandboxTests}/tests/" + machine.succeed(
        "${pkgs.jq}/bin/jq -r 'to_entries[] | select(.value.name == \"capabilities\") | .key' ${sandboxTests}/tests.json"
    ).strip()

    def run_as_user(command):
        return "su - sandbox -c " + shlex.quote(command)

    def run_test(test_filter):
        output = machine.succeed(run_as_user(f"{capabilities} {test_filter} --nocapture --test-threads=1 2>&1"), timeout=180)
        assert re.search(r"test result: ok\. [1-9][0-9]* passed", output), output

    with subtest("disabled user namespaces fail closed"):
        machine.succeed("sysctl -w user.max_user_namespaces=0")
        status, output = machine.execute(run_as_user(
            f"{capabilities} --exact capability_matrix::workspace_read::offline --nocapture 2>&1"
        ), timeout=60)
        assert status != 0, output
        assert "SandboxUnavailable" in output, output
        run_test("--exact capability_matrix::unsandboxed")
        machine.succeed("sysctl -w user.max_user_namespaces=1024")
        run_test("--exact capability_matrix::workspace_read::offline")
  '';
}
