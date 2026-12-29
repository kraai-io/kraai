export function runtimeArtifacts(cargoOutput) {
  const artifacts = cargoOutput.trim().split('\n')
    .filter(Boolean)
    .map(line => JSON.parse(line))
    .filter(message => message.reason === 'compiler-artifact');
  const library = artifacts.find(artifact => artifact.target.name === 'kraai_runtime_node'
    && artifact.target.crate_types.includes('cdylib'));
  const addon = library?.filenames.find(path => /\.(so|dylib|dll)$/.test(path));
  const executable = name => artifacts.find(artifact => artifact.target.name === name)?.executable;
  const acp = executable('kraai-acp');
  const exporter = executable('export-types');
  if (!addon || !acp || !exporter) {
    throw new Error('Cargo did not produce the runtime addon, kraai-acp, and type exporter');
  }
  return { addon, acp, exporter };
}
