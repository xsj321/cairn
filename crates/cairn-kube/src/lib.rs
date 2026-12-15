//! Kubernetes, as Cairn sees it: objects, a store, a cluster provider and the
//! components that turn a connection into a coeffect.

pub mod api;
pub mod certificate;
pub mod client;
pub mod cluster;
pub mod component;
pub mod exec;
pub mod helm;
pub mod kubeconfig;
pub mod live;
pub mod metrics;
pub mod mock;
pub mod object;
pub mod ports;
pub mod rollout;
pub mod store;
pub mod terminal;

pub use client::{ClientError, KubeClient};
pub use cluster::{ClusterHandle, ClusterInfo, ConnectionStatus};
pub use component::{
    CATALOG, CLUSTER, Catalog, CatalogEntry, ClusterConfig, ClusterSource, catalog_component,
    cluster_component,
};
pub use object::{Category, Column, KINDS, Resource, Summary, columns_for, kind_info};
pub use store::Store;
pub mod prometheus;
