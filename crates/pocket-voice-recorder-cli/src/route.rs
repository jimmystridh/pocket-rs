//! How a command reaches the device: straight through this machine's Bluetooth, or
//! through a running agent (the menu bar app or `pocket agent run`), which holds the
//! connection and shares it.

use std::time::Duration;

#[cfg(unix)]
use pocket_voice_recorder::agent::socket::{SocketLink, SocketTransport};
use pocket_voice_recorder::{Advertisement, Link, LinkError, LinkEvents, Result, Transport};

/// A transport that is either the platform's own or an agent's.
#[derive(Debug)]
pub enum Route<'a, T> {
    /// This machine's Bluetooth.
    Direct(&'a T),
    /// A running agent.
    #[cfg(unix)]
    Agent(SocketTransport),
}

/// A connection made through a [`Route`].
#[derive(Debug)]
pub enum RouteLink<L> {
    /// Straight to the device.
    Direct(L),
    /// Through the agent.
    #[cfg(unix)]
    Agent(SocketLink),
}

impl<L: Link> Link for RouteLink<L> {
    async fn take_turn(&self) -> std::result::Result<(), LinkError> {
        match self {
            Self::Direct(link) => link.take_turn().await,
            #[cfg(unix)]
            Self::Agent(link) => link.take_turn().await,
        }
    }

    async fn write_command(&self, payload: &[u8]) -> std::result::Result<(), LinkError> {
        match self {
            Self::Direct(link) => link.write_command(payload).await,
            #[cfg(unix)]
            Self::Agent(link) => link.write_command(payload).await,
        }
    }

    async fn set_audio_subscription(&self, subscribed: bool) -> std::result::Result<(), LinkError> {
        match self {
            Self::Direct(link) => link.set_audio_subscription(subscribed).await,
            #[cfg(unix)]
            Self::Agent(link) => link.set_audio_subscription(subscribed).await,
        }
    }

    async fn disconnect(&self) -> std::result::Result<(), LinkError> {
        match self {
            Self::Direct(link) => link.disconnect().await,
            #[cfg(unix)]
            Self::Agent(link) => link.disconnect().await,
        }
    }
}

impl<T: Transport> Transport for Route<'_, T> {
    type Link = RouteLink<T::Link>;

    async fn scan(&self, duration: Duration) -> Result<Vec<Advertisement>> {
        match self {
            Self::Direct(transport) => transport.scan(duration).await,
            #[cfg(unix)]
            Self::Agent(transport) => transport.scan(duration).await,
        }
    }

    async fn find(&self, address: &str, timeout: Duration) -> Result<Option<Advertisement>> {
        match self {
            Self::Direct(transport) => transport.find(address, timeout).await,
            #[cfg(unix)]
            Self::Agent(transport) => transport.find(address, timeout).await,
        }
    }

    async fn connect(&self, address: &str, timeout: Duration) -> Result<(Self::Link, LinkEvents)> {
        match self {
            Self::Direct(transport) => {
                let (link, events) = transport.connect(address, timeout).await?;
                Ok((RouteLink::Direct(link), events))
            }
            #[cfg(unix)]
            Self::Agent(transport) => {
                let (link, events) = transport.connect(address, timeout).await?;
                Ok((RouteLink::Agent(link), events))
            }
        }
    }
}
