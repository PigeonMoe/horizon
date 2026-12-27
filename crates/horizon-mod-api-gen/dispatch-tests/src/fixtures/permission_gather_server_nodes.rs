mod api {
    #[derive(Debug, PartialEq, Eq)]
    pub struct PermissionDeclaration(pub &'static str);
}

#[test]
fn permission_declarations_append_without_replacing_earlier_providers() {
    use generated::mod_api::PermissionDeclaration;
    struct Provider(&'static str);
    #[mod_api::__subscriptions]
    impl Hooks for Provider {
        fn permission_gather_server_nodes(
            &self,
            _: &dyn ServerHost,
            event: &mut PermissionGatherServerNodesEvent<'_>,
        ) {
            event.nodes.push(PermissionDeclaration(self.0));
        }
    }
    let mut nodes = vec![PermissionDeclaration("builtin")];
    install(
        vec![
            ModEntry::new("area", Box::new(Provider("area.create"))),
            ModEntry::new("guide", Box::new(Provider("guide.read"))),
        ]
        .into(),
    );
    dispatch_permission_gather_server_nodes(&TestHost, &mut nodes);
    assert_eq!(
        nodes,
        ["builtin", "area.create", "guide.read"].map(PermissionDeclaration)
    );
}
