use std::borrow::Cow;
use std::fmt;

/// A service method: one of the five standard ones or a custom method by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Method {
    Find,
    Get,
    Create,
    Patch,
    Remove,
    Custom(Cow<'static, str>),
}

impl Method {
    /// A custom method by name.
    pub fn custom(name: impl Into<Cow<'static, str>>) -> Self {
        Method::Custom(name.into())
    }

    pub fn name(&self) -> &str {
        match self {
            Method::Find => "find",
            Method::Get => "get",
            Method::Create => "create",
            Method::Patch => "patch",
            Method::Remove => "remove",
            Method::Custom(name) => name,
        }
    }

    /// Whether the method works on one record named by an id. `remove` may
    /// also be called without one (see
    /// [`Service::remove_without_id`](crate::Service::remove_without_id)).
    pub fn takes_id(&self) -> bool {
        matches!(self, Method::Get | Method::Patch | Method::Remove)
    }

    pub fn is_custom(&self) -> bool {
        matches!(self, Method::Custom(_))
    }
}

impl From<&str> for Method {
    /// `"find"`, `"get"`, `"create"`, `"patch"` and `"remove"` are the standard
    /// methods; any other name is a custom method.
    fn from(name: &str) -> Self {
        match name {
            "find" => Method::Find,
            "get" => Method::Get,
            "create" => Method::Create,
            "patch" => Method::Patch,
            "remove" => Method::Remove,
            other => Method::Custom(Cow::Owned(other.to_owned())),
        }
    }
}

impl From<String> for Method {
    fn from(name: String) -> Self {
        Method::from(name.as_str())
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
