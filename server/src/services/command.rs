use std::sync::Arc;

use tonic::{Request, Response, Status};

use crate::commands::{CommandOutcome, CommandRequest, Dispatcher, NOT_SUPPORTED};
use crate::proto;
use crate::state::StateCache;

pub struct CommandServiceImpl {
    state: Arc<StateCache>,
    dispatcher: Arc<Dispatcher>,
}

impl CommandServiceImpl {
    pub fn new(state: Arc<StateCache>, dispatcher: Arc<Dispatcher>) -> Self {
        Self { state, dispatcher }
    }
}

fn failure(reason: String) -> Response<proto::SendCommandResponse> {
    Response::new(proto::SendCommandResponse {
        result: proto::CommandResult::Failure as i32,
        reason,
    })
}

#[tonic::async_trait]
impl proto::command_service_server::CommandService for CommandServiceImpl {
    async fn send_command(
        &self,
        request: Request<proto::SendCommandRequest>,
    ) -> Result<Response<proto::SendCommandResponse>, Status> {
        let request = CommandRequest::from_proto(request.into_inner())?;

        // Ahead of the lookups so a kind outside the advertised set always gets
        // the same answer, whichever group or zone it names. `Dispatcher::send`
        // enforces it again; this copy only fixes the order of the two replies.
        if !self.dispatcher.supports(request.kind()) {
            return Ok(failure(NOT_SUPPORTED.to_string()));
        }

        let command = match request.resolve(&self.state) {
            Ok(command) => command,
            Err(reason) => return Ok(failure(reason)),
        };

        let (result, reason) = match self.dispatcher.send(command).await {
            CommandOutcome::Success => (proto::CommandResult::Success, String::new()),
            CommandOutcome::Failure(reason) => (proto::CommandResult::Failure, reason),
        };
        Ok(Response::new(proto::SendCommandResponse {
            result: result as i32,
            reason,
        }))
    }
}
