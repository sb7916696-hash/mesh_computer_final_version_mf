//! gRPC control-plane services backed by the same [`AppState`] as REST.
//!
//! The coordinator exposes these for external agents that prefer gRPC over the
//! REST worker endpoints. Both paths mutate identical state.

use std::sync::Arc;

use mesh_proto::common::{ClusterId, NodeId};
use mesh_proto::cluster::cluster_service_server::ClusterService;
use mesh_proto::worker::worker_service_server::WorkerService;
use tonic::{Request, Response, Status};

use crate::state::{AppState, HeartbeatRequest, RegisterNodeRequest};

#[derive(Clone)]
pub struct ClusterServiceImpl {
    pub state: Arc<AppState>,
}

#[tonic::async_trait]
impl ClusterService for ClusterServiceImpl {
    async fn create_room(
        &self,
        request: Request<mesh_proto::cluster::CreateRoomRequest>,
    ) -> Result<Response<mesh_proto::cluster::CreateRoomResponse>, Status> {
        let req = request.into_inner();
        tracing::info!(room = %req.room_name, "create_room");

        let cluster = self.state.cluster_view();
        let code = self.state.create_pairing_code();

        Ok(Response::new(mesh_proto::cluster::CreateRoomResponse {
            cluster_id: Some(ClusterId {
                value: cluster.cluster_id,
            }),
            pairing_code: code.code,
        }))
    }

    async fn join_room(
        &self,
        request: Request<mesh_proto::cluster::JoinRoomRequest>,
    ) -> Result<Response<mesh_proto::cluster::JoinRoomResponse>, Status> {
        let req = request.into_inner();
        match self.state.verify_pairing_code(&req.pairing_code) {
            Ok(true) => {
                let node_id = format!("node-{}", uuid::Uuid::new_v4().simple());
                Ok(Response::new(mesh_proto::cluster::JoinRoomResponse {
                    accepted: true,
                    reason: String::new(),
                    node_id: Some(NodeId { value: node_id }),
                }))
            }
            Ok(false) => Ok(Response::new(mesh_proto::cluster::JoinRoomResponse {
                accepted: false,
                reason: "invalid or expired pairing code".into(),
                node_id: None,
            })),
            Err(e) => Ok(Response::new(mesh_proto::cluster::JoinRoomResponse {
                accepted: false,
                reason: e,
                node_id: None,
            })),
        }
    }

    async fn leave_room(
        &self,
        _request: Request<mesh_proto::cluster::LeaveRoomRequest>,
    ) -> Result<Response<mesh_proto::cluster::LeaveRoomResponse>, Status> {
        Ok(Response::new(mesh_proto::cluster::LeaveRoomResponse { ok: true }))
    }

    async fn get_cluster(
        &self,
        _request: Request<mesh_proto::cluster::GetClusterRequest>,
    ) -> Result<Response<mesh_proto::cluster::GetClusterResponse>, Status> {
        let c = self.state.cluster_view();
        let members = self
            .state
            .list_nodes()
            .into_iter()
            .map(|n| NodeId { value: n.node_id })
            .collect();
        Ok(Response::new(mesh_proto::cluster::GetClusterResponse {
            cluster_id: Some(ClusterId {
                value: c.cluster_id,
            }),
            room_name: c.room_name,
            governance: mesh_proto::common::GovernanceMode::MasterSlave as i32,
            member_ids: members,
        }))
    }
}

#[derive(Clone)]
pub struct WorkerServiceImpl {
    pub state: Arc<AppState>,
}

#[tonic::async_trait]
impl WorkerService for WorkerServiceImpl {
    async fn register(
        &self,
        request: Request<mesh_proto::worker::RegisterRequest>,
    ) -> Result<Response<mesh_proto::worker::RegisterResponse>, Status> {
        let req = request.into_inner();
        let resp = self
            .state
            .register_node(RegisterNodeRequest {
                session: None,
                node_id: req.node_id.map(|n| n.value),
                display_name: req.display_name,
                role: Some(
                    match mesh_proto::common::NodeRole::try_from(req.role) {
                        Ok(mesh_proto::common::NodeRole::Coordinator) => "COORDINATOR",
                        Ok(mesh_proto::common::NodeRole::Hybrid) => "HYBRID",
                        _ => "WORKER",
                    }
                    .to_string(),
                ),
                capabilities: None,
                public_key: Some(req.public_key),
            })
            .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(mesh_proto::worker::RegisterResponse {
            accepted: resp.accepted,
            reason: String::new(),
            lease_duration_ms: resp.lease_duration_ms,
        }))
    }

    async fn heartbeat(
        &self,
        request: Request<mesh_proto::worker::HeartbeatRequest>,
    ) -> Result<Response<mesh_proto::worker::HeartbeatResponse>, Status> {
        let req = request.into_inner();
        let Some(node) = req.node_id else {
            return Err(Status::invalid_argument("missing node_id"));
        };
        let resp = self.state.heartbeat(HeartbeatRequest {
            node_id: node.value,
            rtt_ms: req.rtt_ms,
            capabilities: None,
        });
        Ok(Response::new(mesh_proto::worker::HeartbeatResponse {
            ok: resp.ok,
            server_time_ms: resp.server_time_ms,
        }))
    }

    async fn report_capabilities(
        &self,
        request: Request<mesh_proto::worker::CapabilitiesRequest>,
    ) -> Result<Response<mesh_proto::worker::CapabilitiesResponse>, Status> {
        let req = request.into_inner();
        let Some(node) = req.node_id else {
            return Err(Status::invalid_argument("missing node_id"));
        };
        let caps = serde_json::from_str::<mesh_types::NodeCapabilities>(&req.capabilities_json)
            .unwrap_or_default();
        self.state.heartbeat(HeartbeatRequest {
            node_id: node.value,
            rtt_ms: 0.0,
            capabilities: Some(caps),
        });
        Ok(Response::new(mesh_proto::worker::CapabilitiesResponse { ok: true }))
    }

    async fn assign_task(
        &self,
        request: Request<mesh_proto::worker::AssignTaskRequest>,
    ) -> Result<Response<mesh_proto::worker::AssignTaskResponse>, Status> {
        // Placement is coordinator-authoritative; workers pull work instead of
        // being pushed to. This RPC acknowledges intent for compatibility.
        let req = request.into_inner();
        tracing::info!(task = ?req.task_id, "assign_task requested by worker");
        Ok(Response::new(mesh_proto::worker::AssignTaskResponse {
            accepted: true,
            reason: "pull from /api/v1/worker/next".into(),
        }))
    }
}
