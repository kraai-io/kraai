use nu_engine::command_prelude::*;

#[derive(Clone)]
pub(super) struct MathPi;

impl Command for MathPi {
    fn name(&self) -> &str {
        "math pi"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Nothing, Type::Float)])
            .category(Category::Math)
    }

    fn description(&self) -> &str {
        "Returns the mathematical constant pi."
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        _engine: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(pi(call))
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet<'_>,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(pi(call))
    }
}

fn pi(call: &Call) -> PipelineData {
    Value::float(std::f64::consts::PI, call.head).into_pipeline_data()
}
