use std::sync::{Arc, RwLock};

use common::Frame;

use crate::cmd::Command;
use crate::db::Db;
use crate::view::{Decision, View};

#[derive(Clone)]
pub struct Node {
    pub db: Db,
    pub view: Arc<RwLock<View>>,
}

impl Node {
    pub fn new(view: View) -> Node {
        Node { db: Db::new(), view: Arc::new(RwLock::new(view)) }
    }

    pub fn standalone() -> Node {
        Node::new(View::Standalone)
    }

    pub fn run(&self, cmd: Command) -> Frame {
        let view = self.view.read().unwrap_or_else(|p| p.into_inner());
        for key in cmd.keys() {
            match view.decide(key) {
                Decision::Serve => {}
                Decision::WrongNode(epoch) => return Frame::error(format!("WRONGNODE {epoch}")),
                Decision::TryAgain => return Frame::error("TRYAGAIN key is moving to this node"),
            }
        }
        cmd.execute(&self.db)
    }
}