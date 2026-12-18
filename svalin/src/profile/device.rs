use super::{Device, persistent};

impl<'a> Device<'a> {
    pub fn meta_info(&self) -> Option<&'a persistent::MetaInfo> {
        self.0.persistent.meta_info(self.1.clone())
    }

    pub fn report(&self) -> Option<&'a persistent::Report> {
        self.0.persistent.report(self.1.clone())
    }
}
