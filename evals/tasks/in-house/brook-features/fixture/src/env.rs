use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::value::Value;

pub type Env = Rc<RefCell<Scope>>;

#[derive(Default)]
pub struct Scope {
    values: HashMap<String, Value>,
    parent: Option<Env>,
}

pub fn new_env(parent: Option<Env>) -> Env {
    Rc::new(RefCell::new(Scope {
        values: HashMap::new(),
        parent,
    }))
}

pub fn define(env: &Env, name: &str, value: Value) {
    env.borrow_mut().values.insert(name.to_owned(), value);
}

pub fn get(env: &Env, name: &str) -> Option<Value> {
    let mut scope = Rc::clone(env);
    loop {
        let parent = {
            let current = scope.borrow();
            if let Some(value) = current.values.get(name) {
                return Some(value.clone());
            }
            current.parent.clone()?
        };
        scope = parent;
    }
}

pub fn assign(env: &Env, name: &str, value: Value) -> bool {
    let mut scope = Rc::clone(env);
    loop {
        let parent = {
            let mut current = scope.borrow_mut();
            if let Some(slot) = current.values.get_mut(name) {
                *slot = value;
                return true;
            }
            match current.parent.clone() {
                Some(parent) => parent,
                None => return false,
            }
        };
        scope = parent;
    }
}
