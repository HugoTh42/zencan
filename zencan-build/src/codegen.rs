//! Assemble a dictionary from per-object generators.
use crate::{
    device_config::{
        invalid_max_mappings, DeviceConfig, FrameFormat, PdoDefaultConfig, MAX_MAPPINGS_RANGE,
    },
    errors::CompileError,
    object_build_spec::ObjectImplementation,
    system_objects::{
        CallbackObjectGenerator, CustomObjectGenerator, ObjectGenerator, SystemObjectGenerator,
    },
};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

/// The defaults of a PDO, marked for its direction so that the node checks the objects mapped to it
fn pdo_default(cfg: Option<&PdoDefaultConfig>, transmit: bool) -> TokenStream {
    let direction = if transmit {
        quote!(for_tpdo)
    } else {
        quote!(for_rpdo)
    };
    if let Some(cfg) = cfg {
        let PdoDefaultConfig {
            cob_id,
            extended,
            add_node_id,
            enabled,
            rtr_disabled,
            transmission_type,
            mappings,
        } = cfg;
        let mappings = mappings.iter().map(|m| m.to_object_value());
        quote!(const { &PdoDefaults::new(#cob_id, #extended, #add_node_id, #enabled, #rtr_disabled, #transmission_type, &[#(#mappings),*]).#direction() })
    } else {
        quote!(const { &PdoDefaults::DEFAULT.#direction() })
    }
}

fn validate_pdo_defaults(
    dev: &DeviceConfig,
    specs: &[crate::object_build_spec::ObjectBuildSpec],
) -> Result<(), CompileError> {
    use crate::object_build_spec::ObjectBuildShape;
    // Configs loaded from TOML are checked when parsed; this covers those built in code
    let max_mappings = dev.pdos.max_mappings as usize;
    if !MAX_MAPPINGS_RANGE.contains(&dev.pdos.max_mappings) {
        return Err(CompileError::InvalidPdoDefaults {
            message: invalid_max_mappings(dev.pdos.max_mappings),
        });
    }
    for (transmit, count, defaults) in [
        (true, dev.pdos.num_tpdo, &dev.pdos.tpdo_defaults),
        (false, dev.pdos.num_rpdo, &dev.pdos.rpdo_defaults),
    ] {
        for (&number, cfg) in defaults {
            let invalid = |reason: &str| CompileError::InvalidPdoDefaults {
                message: format!("{}PDO {number}: {reason}", if transmit { "T" } else { "R" }),
            };
            if number >= count as usize {
                return Err(invalid("slot exceeds configured PDO count"));
            }
            let limit = if cfg.extended { 0x1fff_ffff } else { 0x7ff };
            if cfg
                .cob_id
                .checked_add(if cfg.add_node_id { 127 } else { 0 })
                .is_none_or(|id| id > limit)
            {
                return Err(invalid("COB-ID exceeds the CAN identifier range"));
            }
            let mapped_bits = cfg.mappings.iter().map(|m| m.size as usize).sum::<usize>();
            match dev.can.frame_format {
                FrameFormat::Classic => {
                    if mapped_bits > 64 {
                        return Err(invalid("mappings exceed one CAN frame"));
                    }
                }
                FrameFormat::Fd => {
                    if mapped_bits > 8 * FrameFormat::Fd.max_len() {
                        return Err(invalid("mappings exceed one CAN FD frame (64 bytes)"));
                    }
                    if !cfg.rtr_disabled {
                        return Err(invalid(
                            "CAN FD has no remote frames, so rtr_disabled must be set to true",
                        ));
                    }
                }
            }
            // Checked after the frame length, so that too many mappings for a classic frame are
            // reported as exceeding the frame
            if cfg.mappings.len() > max_mappings {
                return Err(invalid(&format!(
                    "more than {max_mappings} mappings, the max_mappings of the [pdos] section"
                )));
            }
            for mapping in &cfg.mappings {
                let object = specs
                    .iter()
                    .find(|s| s.index == mapping.index)
                    .ok_or_else(|| invalid("mapped object does not exist"))?;
                let sub = match &object.shape {
                    ObjectBuildShape::Var(v) => (mapping.sub == 0).then_some(&v.value),
                    ObjectBuildShape::Array(a) => {
                        if mapping.sub == 0 {
                            Some(a.sub0_spec())
                        } else {
                            a.elements().get(mapping.sub as usize - 1)
                        }
                    }
                    ObjectBuildShape::Record(r) => r.subs.get(&mapping.sub).map(|s| &s.spec),
                }
                .ok_or_else(|| invalid("mapped subobject does not exist"))?;
                let allowed = if transmit {
                    sub.pdo_mapping.supports_tpdo() && sub.access_type.is_readable()
                } else {
                    sub.pdo_mapping.supports_rpdo() && sub.access_type.is_writable()
                };
                if !allowed
                    || mapping.size == 0
                    || mapping.size % 8 != 0
                    || mapping.size as usize / 8 > sub.data_type.size()
                {
                    return Err(invalid("incompatible mapping type, width or access"));
                }
                // Only the strings can be written with less data than their size. The node applies
                // the same rule to the mappings written at runtime.
                if !transmit
                    && !sub.data_type.is_str()
                    && (mapping.size as usize / 8) < sub.data_type.size()
                {
                    return Err(invalid(&format!(
                        "only a string can be mapped in part, but {} of the {} bits of 0x{:x}sub{} \
                         are mapped",
                        mapping.size,
                        8 * sub.data_type.size(),
                        mapping.index,
                        mapping.sub
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Check the EMCY section, if any
fn validate_emcy(dev: &DeviceConfig) -> Result<(), CompileError> {
    if let Some(message) = dev.emcy.as_ref().and_then(|e| e.validate().err()) {
        // Report it like the same error found while parsing the TOML file
        return Err(CompileError::DeviceConfig {
            source: crate::device_config::LoadError::TomlParsing {
                source: <toml::de::Error as serde::de::Error>::custom(message),
            },
        });
    }
    Ok(())
}

fn generate(dev: &DeviceConfig) -> Result<TokenStream, CompileError> {
    validate_emcy(dev)?;
    let mut specs = dev.elaborate()?;
    specs.sort_by_key(|s| s.index);
    validate_pdo_defaults(dev, &specs)?;
    let mut definitions = quote!();
    let mut constructors = quote!();
    let mut allocations = quote!();
    let mut getters = quote!();
    let mut entries = vec![];
    let mut resets = quote!();
    for spec in &specs {
        // To the greatest extent possible, generators should handle the differences in how objects
        // are generated, allowing all object types to be treated the same here.
        let generator: Box<dyn ObjectGenerator> = match &spec.implementation {
            ObjectImplementation::Generated => Box::new(CustomObjectGenerator::new(spec.clone())),
            ObjectImplementation::Callback => Box::new(CallbackObjectGenerator::new(spec.clone())),
            ObjectImplementation::System(system_object_kind) => Box::new(
                SystemObjectGenerator::new(spec.clone(), system_object_kind.clone()),
            ),
        };
        // Get types defined by the object
        definitions.extend(generator.type_definitions()?);

        if let Some(instance) = generator.instance()? {
            let var_name = format_ident!("OBJECT{:X}", spec.index);
            let ty = instance.object_type;
            let init = instance.initializer;
            let reset = instance.reset;
            let getter = instance.field_name;

            allocations
                .extend(quote!(static #var_name: StaticStorage<#ty> = StaticStorage::new();));
            constructors.extend(quote!(#var_name.write(#init);));
            getters.extend(quote!(
                #[inline(always)]
                pub fn #getter(&self) -> &'static #ty {
                    // SAFETY: An ObjectDict token is published only after every object is initialized.
                    unsafe { #var_name.assume_init_ref() }
                }
            ));

            if let Some(reset) = reset {
                let reset_tokens = quote! { self.#getter().#reset; };
                let comm = (0x1000..0x2000).contains(&spec.index);
                if comm {
                    resets.extend(reset_tokens);
                } else {
                    resets.extend(
                        quote!(if scope == zencan_node::ResetScope::Application { #reset_tokens }),
                    );
                }
            }
            let index = spec.index;
            entries.push(
                quote!(ODEntryUninit::from_ptr(#index, #var_name.as_ptr() as *const dyn ObjectAccess)),
            );
        }
    }
    let count = entries.len();
    let frame = match dev.can.frame_format {
        FrameFormat::Classic => quote!(zencan_node::common::can::CanMessage),
        FrameFormat::Fd => quote!(zencan_node::common::can::CanFdMessage),
    };
    let max_mappings = proc_macro2::Literal::u8_unsuffixed(dev.pdos.max_mappings);
    let (emcy_type, emcy_storage, emcy_init) = match &dev.emcy {
        Some(emcy) => {
            let active = emcy.max_active_errors as usize;
            let history = emcy.history_size as usize;
            let inhibit = emcy.inhibit_time;
            (
                quote!(zencan_node::emcy::Emcy<'static>),
                quote! {
                    static EMCY_STORAGE: zencan_node::emcy::EmcyStorage<#active, #history> =
                        zencan_node::emcy::EmcyStorage::new();
                },
                quote!(NodeState::with_emcy(
                    rpdos,
                    tpdos,
                    zencan_node::emcy::Emcy::new(&EMCY_STORAGE, #inhibit)
                )),
            )
        }
        None => (
            quote!(zencan_node::emcy::NoEmcy),
            quote!(),
            quote!(NodeState::new(rpdos, tpdos)),
        ),
    };
    let nr = dev.pdos.num_rpdo as usize;
    let nt = dev.pdos.num_tpdo as usize;
    let rp = (0..nr).map(|i| {
        let defaults = pdo_default(dev.pdos.rpdo_defaults.get(&i), false);
        quote!(rpdo_ptr.add(#i).write(Pdo::new(&LOOKUP, &NMT, &rpdo_data[#i], #defaults));)
    });
    let tp = (0..nt).map(|i| {
        let defaults = pdo_default(dev.pdos.tpdo_defaults.get(&i), true);
        quote!(tpdo_ptr.add(#i).write(Pdo::new(&LOOKUP, &NMT, &tpdo_data[#i], #defaults));)
    });
    Ok(quote! {
        #[allow(non_snake_case, unused_imports, dead_code, clippy::redundant_closure)]
        mod objects {
            use zencan_node::SDO_BUFFER_SIZE;
            use zencan_node::common::{i24, u24, protocol::AbortCode};
            use zencan_node::common::object_model::{TimeOfDay, TimeDifference};
            use zencan_node::object_dict::*;
            use zencan_node::pdo::PdoDefaults;
            use zencan_node::storage::StorageCommandObject;
            use zencan_node::priority_queue::PriorityQueue;
            use zencan_node::init_cell::{InitCell, StaticStorage};
            /// The CAN frame type exchanged with the node, as selected by the device config
            pub type Frame = #frame;
            /// The EMCY support of the node: the EMCY producer if the device config has an `[emcy]`
            /// section, otherwise `NoEmcy`
            pub type EmcyState = #emcy_type;
            /// The maximum number of mapping entries per PDO, as selected by the device config
            pub const MAX_PDO_MAPPINGS: usize = #max_mappings;
            // The node types, for PDOs of MAX_PDO_MAPPINGS mapping entries
            type PdoData<'a, F> = zencan_node::pdo::PdoData<'a, F, MAX_PDO_MAPPINGS>;
            type Pdo<'a, F> = zencan_node::pdo::Pdo<'a, F, MAX_PDO_MAPPINGS>;
            type PdoCommObject<'a, F> = zencan_node::pdo::PdoCommObject<'a, F, MAX_PDO_MAPPINGS>;
            type PdoMappingObject<'a, F> =
                zencan_node::pdo::PdoMappingObject<'a, F, MAX_PDO_MAPPINGS>;
            type NodeState<'a, F> = zencan_node::NodeState<'a, F, EmcyState, MAX_PDO_MAPPINGS>;
            type NodeMbox<F> = zencan_node::NodeMbox<F, MAX_PDO_MAPPINGS>;
            #definitions
            #allocations
            #emcy_storage
            static DICT: InitCell<ObjectDict> = InitCell::new();
            static RPDO_DATA: StaticStorage<[PdoData<'static, Frame>; #nr]> = StaticStorage::new();
            static TPDO_DATA: StaticStorage<[PdoData<'static, Frame>; #nt]> = StaticStorage::new();
            static RPDOS: StaticStorage<[Pdo<'static, Frame>; #nr]> = StaticStorage::new();
            static TPDOS: StaticStorage<[Pdo<'static, Frame>; #nt]> = StaticStorage::new();
            static NODE_STATE: StaticStorage<NodeState<'static, Frame>> = StaticStorage::new();
            static NODE_MBOX: StaticStorage<NodeMbox<Frame>> = StaticStorage::new();
            // This buffer is owned exclusively by the mailbox.
            static mut SDO_BUFFER: [u8; SDO_BUFFER_SIZE] = [0; SDO_BUFFER_SIZE];
            // Only pointer representation bytes are formed here, never references
            // to uninitialized objects. This table requires no runtime writes.
            static OD_TABLE: [ODEntryUninit; #count] = [#(#entries),*];
            static TX_QUEUE: PriorityQueue<4, Frame> = PriorityQueue::new();
            static LOOKUP: Lookup = Lookup;
            static NMT: Nmt = Nmt;
            struct Lookup;
            impl ObjectLookup<'static> for Lookup {
                fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> { find_object(get_od().od_table(), index) }
            }
            struct Nmt;
            impl zencan_node::NmtStateAccess for Nmt {
                fn nmt_state(&self) -> zencan_node::common::protocol::NmtState {
                    zencan_node::NmtStateAccess::nmt_state(get_od().node_state())
                }
            }
            /// The generated object dictionary
            ///
            /// Can only be created by `get_od()`, and existence of it proves that the dictionary's
            /// static objects have been initialized.
            pub struct ObjectDict {
                _private: (),
            }
            impl ObjectDict {
                #getters
                #[inline(always)]
                pub fn node_state(&self) -> &'static NodeState<'static, Frame> {
                    // SAFETY: This token is available only after initialization.
                    unsafe { NODE_STATE.assume_init_ref() }
                }
                #[inline(always)]
                pub fn node_mbox(&self) -> &'static NodeMbox<Frame> {
                    // SAFETY: This token is available only after initialization.
                    unsafe { NODE_MBOX.assume_init_ref() }
                }

                /// Restore objects to their default values
                fn reset_defaults(&self, scope: zencan_node::ResetScope) {
                    let _ = scope;
                    #resets
                    for pdo in self.node_state().rpdos().iter().chain(self.node_state().tpdos()) {
                        pdo.init_defaults();
                    }
                }
                #[inline(always)]
                pub fn od_table(&self) -> &'static [ODEntry<'static>] {
                    // SAFETY: The guard publishes all objects before this token.
                    unsafe { ODEntryUninit::assume_init_slice(&OD_TABLE) }
                }
            }

            impl ObjectLookup<'static> for ObjectDict {
                fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> { find_object(self.od_table(), index) }
            }

            impl ObjectDictionary<'static> for ObjectDict {
                fn reset_objects(&self, scope: zencan_node::ResetScope) {
                    self.reset_defaults(scope);
                }

                fn od_table(&self) -> &'static [ODEntry<'static>] {
                    self.od_table()
                }
            }

            /// Get the generated zencan Object Dictionary
            #[inline]
            pub fn get_od() -> &'static ObjectDict {
                match DICT.get() {
                    Some(od) => od,
                    None => init_od(),
                }
            }
            #[cold]
            #[inline(never)]
            fn init_od() -> &'static ObjectDict {
                // SAFETY: The ObjectDict is the token which attests that objects have been
                // initialized. It is not created until after all objects are initialized, and then
                // it provides access to them via accessors. InitCell::get_or_init ensures that no
                // reentrant initialization is allowed, and that if a panic occurs during
                // initialization the cell is poisoned.
                let od = DICT.get_or_init(|| unsafe {

                    let rpdo_data_ptr = RPDO_DATA.as_ptr().cast::<PdoData<'static, Frame>>();
                    for i in 0..#nr { rpdo_data_ptr.add(i).write(PdoData::default()); }
                    let rpdo_data: &'static [PdoData<'static, Frame>; #nr] = &*rpdo_data_ptr.cast();
                    let tpdo_data_ptr = TPDO_DATA.as_ptr().cast::<PdoData<'static, Frame>>();
                    for i in 0..#nt { tpdo_data_ptr.add(i).write(PdoData::default()); }
                    let tpdo_data: &'static [PdoData<'static, Frame>; #nt] = &*tpdo_data_ptr.cast();
                    let rpdo_ptr = RPDOS.as_ptr().cast::<Pdo<'static, Frame>>();
                    #(#rp)*
                    let rpdos: &'static [Pdo<'static, Frame>; #nr] = &*rpdo_ptr.cast();
                    let tpdo_ptr = TPDOS.as_ptr().cast::<Pdo<'static, Frame>>();
                    #(#tp)*
                    let tpdos: &'static [Pdo<'static, Frame>; #nt] = &*tpdo_ptr.cast();
                    let node_state = NODE_STATE.write(#emcy_init);
                    #constructors

                    NODE_MBOX.write(NodeMbox::new_generic(
                        rpdos, tpdos, &TX_QUEUE, &mut *core::ptr::addr_of_mut!(SDO_BUFFER),
                    ));
                    ObjectDict { _private: () }
                });
                od.reset_defaults(zencan_node::ResetScope::Application);
                od
            }

        }
        pub use objects::*;
    })
}

/// Generate a node dictionary from a device configuration.
pub fn device_config_to_string(dev: &DeviceConfig, format: bool) -> Result<String, CompileError> {
    let tokens = generate(dev)?;
    if format {
        Ok(prettyplease::unparse(
            &syn::parse2(tokens).expect("invalid generated Rust"),
        ))
    } else {
        Ok(tokens.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::device_config_to_string;
    use crate::{device_config::DeviceConfig, errors::CompileError};
    use assertables::assert_contains;

    /// A device with 64 mappable one-byte sub objects, whose TPDO 0 maps the first `mapped` of them
    fn config(pdos: &str, can: &str, mapped: usize) -> DeviceConfig {
        let mappings: Vec<String> = (1..=mapped)
            .map(|sub| format!("{{ index = 0x2000, sub = {sub}, size = 8 }}"))
            .collect();
        let values = ["0"; 64].join(", ");
        DeviceConfig::load_from_str(&format!(
            r#"
            device_name = "test"
            {can}
            [identity]
            vendor_id = 0
            product_code = 1
            revision_number = 2

            [pdos]
            {pdos}

            [pdos.tpdo.0]
            enabled = true
            cob_id = 0x180
            add_node_id = true
            rtr_disabled = true
            transmission_type = 254
            mappings = [{mappings}]

            [[objects]]
            index = 0x2000
            parameter_name = "Bytes"
            object_type = "array"
            data_type = "uint8"
            access_type = "rw"
            array_size = 64
            default_value = [{values}]
            pdo_mapping = "both"
            "#,
            mappings = mappings.join(", "),
        ))
        .unwrap()
    }

    const FD: &str = "[can]\nframe_format = \"fd\"";

    /// Generated code with all whitespace removed, to match regardless of formatting
    fn generated_code(config: &DeviceConfig) -> String {
        let code = device_config_to_string(config, false).unwrap();
        code.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn error_message(config: &DeviceConfig) -> String {
        match device_config_to_string(config, false).unwrap_err() {
            CompileError::InvalidPdoDefaults { message } => message,
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn default_max_mappings_is_exported_as_8() {
        let code = generated_code(&config("", "", 8));
        assert_contains!(code, "pubconstMAX_PDO_MAPPINGS:usize=8;");
        // The generated types are built for it
        assert_contains!(
            code,
            "typeNodeMbox<F>=zencan_node::NodeMbox<F,MAX_PDO_MAPPINGS>;"
        );
        assert_contains!(
            code,
            "typePdoData<'a,F>=zencan_node::pdo::PdoData<'a,F,MAX_PDO_MAPPINGS>;"
        );
    }

    #[test]
    fn max_mappings_is_exported() {
        let code = generated_code(&config("max_mappings = 64", FD, 64));
        assert_contains!(code, "pubconstMAX_PDO_MAPPINGS:usize=64;");
        let code = generated_code(&config("max_mappings = 2", "", 2));
        assert_contains!(code, "pubconstMAX_PDO_MAPPINGS:usize=2;");
    }

    #[test]
    fn defaults_are_limited_to_max_mappings() {
        // Exactly max_mappings entries are accepted, one more is not, in both frame formats
        for (max_mappings, can) in [(2, ""), (4, FD), (8, FD), (16, FD), (64, FD)] {
            let pdos = format!("max_mappings = {max_mappings}");
            assert!(device_config_to_string(&config(&pdos, can, max_mappings), false).is_ok());
            if max_mappings < 64 {
                assert_contains!(
                    error_message(&config(&pdos, can, max_mappings + 1)),
                    &format!("TPDO 0: more than {max_mappings} mappings")
                );
            }
        }
        // The default limit is 8
        assert!(device_config_to_string(&config("", FD, 8), false).is_ok());
        assert_contains!(error_message(&config("", FD, 9)), "more than 8 mappings");
    }

    #[test]
    fn frame_length_still_limits_defaults() {
        // 9 one-byte entries fit in 16 mapping entries, but not in a classic frame
        assert_contains!(
            error_message(&config("max_mappings = 16", "", 9)),
            "mappings exceed one CAN frame"
        );
        assert!(device_config_to_string(&config("max_mappings = 16", "", 8), false).is_ok());
        // 64 two-byte entries do not fit in a CAN FD frame
        let mut wide = config("max_mappings = 64", FD, 64);
        wide.objects.clear();
        wide.objects = DeviceConfig::load_from_str(
            r#"
            device_name = "test"
            [identity]
            vendor_id = 0
            product_code = 1
            revision_number = 2
            [[objects]]
            index = 0x2000
            object_type = "array"
            data_type = "uint16"
            access_type = "rw"
            array_size = 64
            pdo_mapping = "both"
            "#,
        )
        .unwrap()
        .objects;
        for mapping in &mut wide.pdos.tpdo_defaults.get_mut(&0).unwrap().mappings {
            mapping.size = 16;
        }
        assert_contains!(
            error_message(&wide),
            "mappings exceed one CAN FD frame (64 bytes)"
        );
    }

    #[test]
    fn max_mappings_set_in_code_is_validated() {
        for value in [0, 65] {
            let mut config = config("", "", 1);
            config.pdos.max_mappings = value;
            assert_contains!(
                error_message(&config),
                &format!("max_mappings is {value}, but must be between 1 and 64")
            );
        }
    }
}

#[cfg(test)]
mod emcy_tests {
    use super::*;
    use assertables::{assert_contains, assert_not_contains};

    fn generate_code(extra: &str) -> Result<String, CompileError> {
        let config = DeviceConfig::load_from_str(&format!(
            r#"
            device_name = "test"
            [identity]
            vendor_id = 0
            product_code = 1
            revision_number = 2
            {extra}
            "#
        ))
        .unwrap();
        device_config_to_string(&config, true)
    }

    #[test]
    fn test_code_without_emcy() {
        let code = generate_code("").unwrap();
        assert_contains!(
            code.as_str(),
            "pub type EmcyState = zencan_node::emcy::NoEmcy;"
        );
        assert_contains!(code.as_str(), "NodeState::new(rpdos, tpdos)");
        assert_not_contains!(code.as_str(), "EMCY_STORAGE");
        assert_not_contains!(code.as_str(), "with_emcy");
        assert_not_contains!(code.as_str(), "ErrorRegisterObject");
    }

    #[test]
    fn test_code_with_emcy() {
        let code =
            generate_code("[emcy]\nmax_active_errors = 3\nhistory_size = 5\ninhibit_time = 7")
                .unwrap();
        assert_contains!(
            code.as_str(),
            "pub type EmcyState = zencan_node::emcy::Emcy<'static>;"
        );
        assert_contains!(code.as_str(), "EmcyStorage<3usize, 5usize>");
        assert_contains!(code.as_str(), "NodeState::with_emcy(");
        assert_contains!(code.as_str(), "Emcy::new(&EMCY_STORAGE, 7u16)");
        assert_not_contains!(code.as_str(), "NodeState::new(rpdos, tpdos)");
        for object in [
            "ErrorRegisterObject",
            "ErrorHistoryObject",
            "EmcyCobIdObject",
            "EmcyInhibitTimeObject",
        ] {
            assert_contains!(code.as_str(), object);
        }
    }

    #[test]
    fn test_invalid_emcy_sizes_fail_generation() {
        // The loader rejects these, but a config can also be built programmatically
        for (active, history) in [(0, 8), (8, 0), (8, 255)] {
            let mut config = DeviceConfig::load_from_str(
                r#"
                device_name = "test"
                [identity]
                vendor_id = 0
                product_code = 1
                revision_number = 2
                [emcy]
                "#,
            )
            .unwrap();
            let emcy = config.emcy.as_mut().unwrap();
            emcy.max_active_errors = active;
            emcy.history_size = history;
            let err = device_config_to_string(&config, false).unwrap_err();
            assert_contains!(err.to_string().as_str(), "[emcy]");
        }
    }
}
