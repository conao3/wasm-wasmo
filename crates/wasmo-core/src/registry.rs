//! The emulated services and the names requests, ARNs, and calls find them by.

use std::collections::HashMap;

use crate::service::Service;
use crate::services::lambda::Lambda;

/// Identifies a service of a `Services`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceId(usize);

const LAMBDA: ServiceId = ServiceId(0);

/// Lambda is held by its own type because the dispatcher drives invocations
/// and event source mappings through more than the `Service` interface.
pub struct Services {
    lambda: Lambda,
    others: Vec<Box<dyn Service>>,
    by_name: HashMap<&'static str, ServiceId>,
    /// Services sharing a signing name keep their registration order.
    by_signing_name: HashMap<&'static str, Vec<ServiceId>>,
    by_arn_service: HashMap<&'static str, ServiceId>,
}

impl Default for Services {
    fn default() -> Self {
        let mut services = Self {
            lambda: Lambda::default(),
            others: crate::services::others(),
            by_name: HashMap::new(),
            by_signing_name: HashMap::new(),
            by_arn_service: HashMap::new(),
        };
        for id in services.ids() {
            let service = services.get(id);
            let (name, signing, arn) = (
                service.name(),
                service.signing_name(),
                service.arn_service(),
            );
            services.by_name.insert(name, id);
            services
                .by_signing_name
                .entry(signing)
                .or_default()
                .push(id);
            services.by_arn_service.entry(arn).or_insert(id);
        }
        services
    }
}

impl Services {
    pub fn ids(&self) -> impl Iterator<Item = ServiceId> + use<> {
        (0..=self.others.len()).map(ServiceId)
    }

    pub fn iter(&self) -> impl Iterator<Item = &dyn Service> {
        self.ids().map(|id| self.get(id))
    }

    pub fn get(&self, id: ServiceId) -> &dyn Service {
        match id.0.checked_sub(1) {
            None => &self.lambda,
            Some(i) => self.others[i].as_ref(),
        }
    }

    pub fn get_mut(&mut self, id: ServiceId) -> &mut dyn Service {
        match id.0.checked_sub(1) {
            None => &mut self.lambda,
            Some(i) => self.others[i].as_mut(),
        }
    }

    pub fn lambda_id(&self) -> ServiceId {
        LAMBDA
    }

    pub fn lambda(&self) -> &Lambda {
        &self.lambda
    }

    pub fn lambda_mut(&mut self) -> &mut Lambda {
        &mut self.lambda
    }

    /// The service whose model is called `name`.
    pub fn by_name(&self, name: &str) -> Option<ServiceId> {
        self.by_name.get(name).copied()
    }

    /// The services requests signed for `name` may address.
    pub fn by_signing_name(&self, name: &str) -> &[ServiceId] {
        self.by_signing_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// The service that owns ARNs with the service segment `service`.
    pub fn by_arn_service(&self, service: &str) -> Option<ServiceId> {
        self.by_arn_service.get(service).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_service_by_its_model_name() {
        let services = Services::default();
        for id in services.ids() {
            let service = services.get(id);
            assert_eq!(service.name(), service.model().name);
            assert_eq!(services.by_name(service.name()), Some(id));
            assert!(
                services
                    .by_signing_name(service.signing_name())
                    .contains(&id)
            );
        }
        assert_eq!(services.iter().count(), 19);
        assert_eq!(services.by_name("lambda"), Some(services.lambda_id()));
        assert_eq!(services.by_name("ec2"), None);
    }

    #[test]
    fn shared_names_resolve_to_the_first_registered_service() {
        let services = Services::default();
        let names = |ids: &[ServiceId]| -> Vec<&str> {
            ids.iter().map(|id| services.get(*id).name()).collect()
        };
        assert_eq!(
            names(services.by_signing_name("dynamodb")),
            ["dynamodb", "dynamodbstreams"]
        );
        assert_eq!(
            names(services.by_signing_name("apigateway")),
            ["apigateway", "apigatewayv2"]
        );
        assert_eq!(
            services.by_arn_service("dynamodb"),
            services.by_name("dynamodb")
        );
        assert_eq!(
            services.by_arn_service("cloudwatch"),
            services.by_name("cloudwatch")
        );
    }
}
