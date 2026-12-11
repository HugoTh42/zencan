//! Elaboration creates the object dictionary build specification from a device config

use std::collections::{BTreeMap, HashMap};

use zencan_common::object_model::{
    AccessType, ArraySpec, DataType, DefaultValue, PdoMappable, SubObjectSpec, VarSpec,
};

use crate::{
    device_config::{
        AutoStartConfig, BootloaderConfig, DeviceConfig, EmcyConfig, ObjectDefinition,
    },
    errors::CompileError,
    object_build_spec::{
        ObjectBuildShape, ObjectBuildSpec, ObjectImplementation, RecordBuildSpec,
        SubObjectBuildSpec, SubObjectImplemention, SystemObjectKind,
    },
};

fn mandatory_objects(config: &DeviceConfig) -> Vec<ObjectBuildSpec> {
    let mut objects = vec![
        ObjectBuildSpec {
            index: 0x1000,
            parameter_name: "Device Type".to_string(),
            object_name: "object1000".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Device Type".to_string(),
                    data_type: DataType::UInt32,
                    access_type: AccessType::Const,
                    default_value: Some(DefaultValue::Integer(config.device_type as i64)),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: ObjectImplementation::Generated,
        },
        ObjectBuildSpec {
            index: 0x1001,
            parameter_name: "Error Register".to_string(),
            object_name: "object1001".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Error Register".to_string(),
                    data_type: DataType::UInt8,
                    access_type: AccessType::Ro,
                    default_value: Some(DefaultValue::Integer(0x00000000)),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: if config.emcy.is_some() {
                ObjectImplementation::System(SystemObjectKind::ErrorRegister)
            } else {
                ObjectImplementation::Generated
            },
        },
        ObjectBuildSpec {
            index: 0x1008,
            parameter_name: "Manufacturer Device Name".to_string(),
            object_name: "object1008".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Manufacturer Device Name".to_string(),
                    data_type: DataType::VisibleString(config.device_name.len()),
                    access_type: AccessType::Const,
                    default_value: Some(DefaultValue::String(config.device_name.clone())),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: ObjectImplementation::Generated,
        },
        ObjectBuildSpec {
            index: 0x1009,
            parameter_name: "Manufacturer Hardware Version".to_string(),
            object_name: "object1009".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Manufacturer Hardware Version".to_string(),
                    data_type: DataType::VisibleString(config.hardware_version.len()),
                    access_type: AccessType::Const,
                    default_value: Some(DefaultValue::String(config.hardware_version.clone())),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: ObjectImplementation::Generated,
        },
        ObjectBuildSpec {
            index: 0x100A,
            parameter_name: "Manufacturer Software Version".to_string(),
            object_name: "object100A".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Manufacturer Software Version".to_string(),
                    data_type: DataType::VisibleString(config.software_version.len()),
                    access_type: AccessType::Const,
                    default_value: Some(DefaultValue::String(config.software_version.clone())),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: ObjectImplementation::Generated,
        },
        ObjectBuildSpec {
            index: 0x1017,
            parameter_name: "Heartbeat Producer Time (ms)".to_string(),
            object_name: "object1017".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Heartbeat Producer Time (ms)".to_string(),
                    data_type: DataType::UInt16,
                    access_type: AccessType::Const,
                    default_value: Some(DefaultValue::Integer(config.heartbeat_period as i64)),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
            }),
            implementation: ObjectImplementation::Generated,
        },
        ObjectBuildSpec {
            index: 0x1018,
            parameter_name: "Identity".to_string(),
            object_name: "object1018".to_string(),
            shape: ObjectBuildShape::Record(RecordBuildSpec {
                subs: BTreeMap::from([
                    (
                        1,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Vendor ID".to_string(),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Const,
                                default_value: Some(DefaultValue::Integer(
                                    config.identity.vendor_id as i64,
                                )),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Storage,
                            field_name: Some("vendor_id".to_string()),
                        },
                    ),
                    (
                        2,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Product Code".to_string(),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Const,
                                default_value: Some(DefaultValue::Integer(
                                    config.identity.product_code as i64,
                                )),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Storage,
                            field_name: Some("product_code".to_string()),
                        },
                    ),
                    (
                        3,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Revision Number".to_string(),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Const,
                                default_value: Some(DefaultValue::Integer(
                                    config.identity.revision_number as i64,
                                )),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Storage,
                            field_name: Some("revision".to_string()),
                        },
                    ),
                    (
                        4,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Serial Number".to_string(),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Const,
                                default_value: Some(DefaultValue::Integer(0)),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Storage,
                            field_name: Some("serial".to_string()),
                        },
                    ),
                ]),
            }),
            implementation: ObjectImplementation::System(SystemObjectKind::Identity {
                vendor: config.identity.vendor_id,
                product: config.identity.product_code,
                revision: config.identity.revision_number,
            }),
        },
    ];

    let (create_autostart, default) = match config.autostart {
        AutoStartConfig::Disabled => (true, 0),
        AutoStartConfig::Enabled => (true, 1),
        AutoStartConfig::Unsupported => (false, 0),
    };
    if create_autostart {
        objects.push(ObjectBuildSpec {
            index: 0x5000,
            parameter_name: "Auto Start".to_string(),
            object_name: "object5000".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Auto Start".to_string(),
                    data_type: DataType::UInt8,
                    access_type: AccessType::Rw,
                    default_value: Some(DefaultValue::Integer(default)),
                    pdo_mapping: PdoMappable::None,
                    persist: true,
                },
            }),
            implementation: ObjectImplementation::Generated,
        });
    }

    objects
}

/// Create PDO related object specifications
///
/// Each mapping object declares `max_mappings` mapping entries, the number the node supports.
fn pdo_objects(num_rpdo: usize, num_tpdo: usize, max_mappings: u8) -> Vec<ObjectBuildSpec> {
    let mut objects = Vec::new();

    fn add_objects(objects: &mut Vec<ObjectBuildSpec>, i: usize, tx: bool, max_mappings: u8) {
        let pdo_type = if tx { "TPDO" } else { "RPDO" };
        let comm_index = if tx { 0x1800 } else { 0x1400 };
        let mapping_index = if tx { 0x1A00 } else { 0x1600 };

        objects.push(ObjectBuildSpec {
            index: comm_index + i as u16,
            parameter_name: format!("{}{} Communication Parameter", pdo_type, i),
            object_name: format!("{}{}_comm", pdo_type.to_lowercase(), i),
            implementation: ObjectImplementation::System(SystemObjectKind::Pdo),

            shape: ObjectBuildShape::Record(RecordBuildSpec {
                subs: BTreeMap::from_iter([
                    (
                        1,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: format!("COB-ID for {}{}", pdo_type, i),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Rw,
                                default_value: None,
                                pdo_mapping: PdoMappable::None,
                                persist: true,
                            },
                            field_name: Some("cob_id".to_string()),
                            implementation: SubObjectImplemention::Storage,
                        },
                    ),
                    (
                        2,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: format!("Transmission type for {}{}", pdo_type, i),
                                data_type: DataType::UInt8,
                                access_type: AccessType::Rw,
                                default_value: None,
                                pdo_mapping: PdoMappable::None,
                                persist: true,
                            },
                            field_name: Some("transmission_type".to_string()),
                            implementation: SubObjectImplemention::Storage,
                        },
                    ),
                ]),
            }),
        });

        let mut mapping_subs = BTreeMap::new();

        mapping_subs.insert(
            0,
            SubObjectBuildSpec {
                spec: SubObjectSpec {
                    parameter_name: "Valid Mappings".to_string(),
                    data_type: DataType::UInt8,
                    access_type: AccessType::Rw,
                    default_value: Some(DefaultValue::Integer(0)),
                    pdo_mapping: PdoMappable::None,
                    persist: true,
                },
                field_name: None,
                implementation: SubObjectImplemention::Storage,
            },
        );

        for sub in 1..=max_mappings {
            mapping_subs.insert(
                sub,
                SubObjectBuildSpec {
                    spec: SubObjectSpec {
                        parameter_name: format!("{}{} Mapping App Object {}", pdo_type, i, sub),
                        data_type: DataType::UInt32,
                        access_type: AccessType::Rw,
                        default_value: None,
                        pdo_mapping: PdoMappable::None,
                        persist: true,
                    },
                    field_name: None,
                    implementation: SubObjectImplemention::Storage,
                },
            );
        }

        objects.push(ObjectBuildSpec {
            index: mapping_index + i as u16,
            object_name: format!("{}{}_mapping", pdo_type.to_lowercase(), i),
            parameter_name: format!("{}{} Mapping Parameters", pdo_type, i),
            implementation: ObjectImplementation::System(SystemObjectKind::Pdo),
            shape: ObjectBuildShape::Record(RecordBuildSpec { subs: mapping_subs }),
        });
    }
    for i in 0..num_rpdo {
        add_objects(&mut objects, i, false, max_mappings);
    }
    for i in 0..num_tpdo {
        add_objects(&mut objects, i, true, max_mappings);
    }
    objects
}

fn bootloader_objects(cfg: &BootloaderConfig) -> Vec<ObjectBuildSpec> {
    let mut objects = Vec::new();

    if cfg.sections.is_empty() {
        return objects;
    }
    objects.push(ObjectBuildSpec {
        index: 0x5500,
        parameter_name: "Bootloader Info".into(),
        object_name: "object5500".to_string(),
        implementation: ObjectImplementation::System(SystemObjectKind::BootloaderInfo {
            application: cfg.application,
            num_sections: cfg.sections.len(),
        }),
        shape: ObjectBuildShape::Record(RecordBuildSpec {
            subs: BTreeMap::from([
                (
                    1,
                    SubObjectBuildSpec {
                        spec: SubObjectSpec {
                            parameter_name: "Bootloader Config".into(),
                            data_type: DataType::UInt32,
                            access_type: AccessType::Ro,
                            default_value: Some(0.into()),
                            pdo_mapping: PdoMappable::None,
                            persist: false,
                        },
                        implementation: SubObjectImplemention::Storage,
                        field_name: Some("config".into()),
                    },
                ),
                (
                    2,
                    SubObjectBuildSpec {
                        spec: SubObjectSpec {
                            parameter_name: "Number of Section".into(),
                            data_type: DataType::UInt8,
                            access_type: AccessType::Ro,
                            default_value: Some(cfg.sections.len().into()),
                            pdo_mapping: PdoMappable::None,
                            persist: false,
                        },
                        implementation: SubObjectImplemention::Storage,
                        field_name: Some("num_sections".into()),
                    },
                ),
                (
                    3,
                    SubObjectBuildSpec {
                        spec: SubObjectSpec {
                            parameter_name: "Reset to Bootloader Command".into(),
                            data_type: DataType::UInt32,
                            access_type: AccessType::Wo,
                            default_value: None,
                            pdo_mapping: PdoMappable::None,
                            persist: false,
                        },
                        implementation: SubObjectImplemention::Storage,
                        field_name: None,
                    },
                ),
            ]),
        }),
    });

    for (i, section) in cfg.sections.iter().enumerate() {
        objects.push(ObjectBuildSpec {
            index: 0x5510 + i as u16,
            parameter_name: format!("Bootloader Section {i}"),
            object_name: format!("object{:x}", 0x5510 + i as u16),
            implementation: ObjectImplementation::System(SystemObjectKind::BootloaderSection {
                name: section.name.clone(),
                size: section.size,
            }),
            shape: ObjectBuildShape::Record(RecordBuildSpec {
                subs: BTreeMap::from([
                    (
                        1,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Mode bits".into(),
                                data_type: DataType::UInt8,
                                access_type: AccessType::Const,
                                default_value: None,
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Callback,
                            field_name: None,
                        },
                    ),
                    (
                        2,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Section Name".into(),
                                data_type: DataType::VisibleString(0),
                                access_type: AccessType::Const,
                                default_value: Some(section.name.as_str().into()),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Callback,
                            field_name: None,
                        },
                    ),
                    (
                        3,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Section Size".into(),
                                data_type: DataType::UInt32,
                                access_type: AccessType::Const,
                                default_value: Some((section.size as i64).into()),
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Callback,
                            field_name: None,
                        },
                    ),
                    (
                        4,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Erase Command".into(),
                                data_type: DataType::UInt8,
                                access_type: AccessType::Wo,
                                default_value: None,
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Callback,
                            field_name: None,
                        },
                    ),
                    (
                        5,
                        SubObjectBuildSpec {
                            spec: SubObjectSpec {
                                parameter_name: "Data".into(),
                                data_type: DataType::Domain,
                                access_type: AccessType::Rw,
                                default_value: None,
                                pdo_mapping: PdoMappable::None,
                                persist: false,
                            },
                            implementation: SubObjectImplemention::Callback,
                            field_name: None,
                        },
                    ),
                ]),
            }),
        });
    }

    objects
}

fn object_storage_objects() -> Vec<ObjectBuildSpec> {
    vec![ObjectBuildSpec {
        index: 0x1010,
        parameter_name: "Object Save Command".to_string(),
        object_name: "object1010".to_string(),
        implementation: ObjectImplementation::System(SystemObjectKind::StorageCommand),
        shape: ObjectBuildShape::Array(ArraySpec::new(vec![SubObjectSpec {
            parameter_name: "Object Save Command".to_string(),
            data_type: DataType::UInt32,
            access_type: AccessType::Rw,
            default_value: None,
            pdo_mapping: PdoMappable::None,
            persist: false,
        }])),
    }]
}

/// Create the EMCY object specifications, other than the error register (0x1001), which is always
/// present
fn emcy_objects(cfg: &EmcyConfig) -> Vec<ObjectBuildSpec> {
    let history_element = SubObjectSpec {
        parameter_name: "Standard Error Field".to_string(),
        data_type: DataType::UInt32,
        access_type: AccessType::Ro,
        default_value: None,
        pdo_mapping: PdoMappable::None,
        persist: false,
    };
    vec![
        ObjectBuildSpec {
            index: 0x1003,
            parameter_name: "Pre-defined Error Field".to_string(),
            object_name: "object1003".to_string(),
            // Sub 0 is the number of records, and is writable: writing 0 clears the history
            shape: ObjectBuildShape::Array(ArraySpec::new_custom_sub0(
                SubObjectSpec {
                    parameter_name: "Number of Errors".to_string(),
                    data_type: DataType::UInt8,
                    access_type: AccessType::Rw,
                    default_value: Some(DefaultValue::Integer(0)),
                    pdo_mapping: PdoMappable::None,
                    persist: false,
                },
                vec![history_element; cfg.history_size as usize],
            )),
            implementation: ObjectImplementation::System(SystemObjectKind::ErrorHistory),
        },
        ObjectBuildSpec {
            index: 0x1014,
            parameter_name: "COB-ID EMCY".to_string(),
            object_name: "object1014".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "COB-ID EMCY".to_string(),
                    data_type: DataType::UInt32,
                    access_type: AccessType::Rw,
                    // The default is 0x80 + node ID, which depends on the node ID
                    default_value: None,
                    pdo_mapping: PdoMappable::None,
                    persist: true,
                },
            }),
            implementation: ObjectImplementation::System(SystemObjectKind::EmcyCobId),
        },
        ObjectBuildSpec {
            index: 0x1015,
            parameter_name: "Inhibit Time EMCY".to_string(),
            object_name: "object1015".to_string(),
            shape: ObjectBuildShape::Var(VarSpec {
                value: SubObjectSpec {
                    parameter_name: "Inhibit Time EMCY".to_string(),
                    data_type: DataType::UInt16,
                    access_type: AccessType::Rw,
                    default_value: Some(DefaultValue::Integer(cfg.inhibit_time as i64)),
                    pdo_mapping: PdoMappable::None,
                    persist: true,
                },
            }),
            implementation: ObjectImplementation::System(SystemObjectKind::EmcyInhibitTime),
        },
    ]
}

fn elaborate_generated_object(def: &ObjectDefinition) -> ObjectBuildSpec {
    let shape = match &def.object {
        crate::device_config::Object::Var(var_definition) => ObjectBuildShape::Var(VarSpec {
            value: SubObjectSpec {
                parameter_name: def.parameter_name.clone(),
                data_type: var_definition.data_type,
                access_type: var_definition.access_type,
                default_value: var_definition.default_value.clone(),
                pdo_mapping: var_definition.pdo_mapping,
                persist: var_definition.persist,
            },
        }),
        crate::device_config::Object::Array(array_definition) => {
            let mut elements = Vec::new();
            for i in 0..array_definition.array_size {
                let default_value = array_definition.default_value.as_ref().map(|defaults| {
                    defaults
                        .get(i)
                        .unwrap_or_else(|| {
                            panic!(
                                "Not enough default value for array in object 0x{:x}",
                                def.index
                            )
                        })
                        .clone()
                });
                elements.push(SubObjectSpec {
                    parameter_name: format!("{} {}", def.parameter_name, i),
                    data_type: array_definition.data_type,
                    access_type: array_definition.access_type,
                    default_value,
                    pdo_mapping: array_definition.pdo_mapping,
                    persist: array_definition.persist,
                })
            }
            ObjectBuildShape::Array(ArraySpec::new(elements))
        }
        crate::device_config::Object::Record(record_definition) => {
            let mut subs = BTreeMap::new();
            for sub in &record_definition.subs {
                subs.insert(
                    sub.sub_index,
                    SubObjectBuildSpec {
                        spec: SubObjectSpec {
                            parameter_name: sub.parameter_name.clone(),
                            data_type: sub.data_type,
                            access_type: sub.access_type,
                            default_value: sub.default_value.clone(),
                            pdo_mapping: sub.pdo_mapping,
                            persist: sub.persist,
                        },
                        // Note: Future device config implementation will allow
                        // for sub-object calbacks. For now, they are always
                        // generated as storage
                        implementation: SubObjectImplemention::Storage,
                        field_name: sub.field_name.clone(),
                    },
                );
            }
            ObjectBuildShape::Record(RecordBuildSpec { subs })
        }
    };
    let implementation = if def.application_callback {
        ObjectImplementation::Callback
    } else {
        ObjectImplementation::Generated
    };
    ObjectBuildSpec {
        index: def.index,
        parameter_name: def.parameter_name.clone(),
        object_name: format!("object{:04x}", def.index),
        shape,
        implementation,
    }
}

impl DeviceConfig {
    /// Create the specs for an object dictionary from a DeviceConfig
    pub fn elaborate(&self) -> Result<Vec<ObjectBuildSpec>, CompileError> {
        let mut objects = Vec::new();
        // Add the mandatory objects that all systems contain
        objects.extend(mandatory_objects(self));
        // Add EMCY objects
        if let Some(emcy) = &self.emcy {
            objects.extend(emcy_objects(emcy));
        }
        // Add PDO objects
        objects.extend(pdo_objects(
            self.pdos.num_rpdo as usize,
            self.pdos.num_tpdo as usize,
            self.pdos.max_mappings,
        ));
        // Add user-defined objects
        for custom_obj in &self.objects {
            objects.push(elaborate_generated_object(custom_obj));
        }
        // Add bootloader objects
        objects.extend(bootloader_objects(&self.bootloader));
        // Add object storage command object
        if self.support_storage {
            objects.extend(object_storage_objects());
        }

        // Check ID uniqueness
        let mut ids: HashMap<u16, &ObjectBuildSpec> = HashMap::new();
        for obj in &objects {
            if ids.contains_key(&obj.index) {
                return Err(CompileError::DuplicateObjectIndex {
                    object1: Box::new(ids[&obj.index].into()),
                    object2: Box::new(obj.into()),
                });
            }
            ids.insert(obj.index, obj);
        }
        Ok(objects)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        device_config::DeviceConfig,
        object_build_spec::{ObjectBuildShape, ObjectBuildSpec},
    };

    fn elaborate(pdos: &str) -> Vec<ObjectBuildSpec> {
        DeviceConfig::load_from_str(&format!(
            "device_name = \"test\"\n[identity]\nvendor_id = 0\nproduct_code = 1\n\
             revision_number = 2\n[pdos]\nnum_rpdo = 2\nnum_tpdo = 3\n{pdos}\n"
        ))
        .unwrap()
        .elaborate()
        .unwrap()
    }

    /// The sub indices of the mapping objects at 0x1600.. (RPDO) and 0x1A00.. (TPDO)
    fn mapping_subs(objects: &[ObjectBuildSpec]) -> Vec<Vec<u8>> {
        objects
            .iter()
            .filter(|o| (0x1600..0x1800).contains(&o.index) || (0x1A00..0x1C00).contains(&o.index))
            .map(|o| match &o.shape {
                ObjectBuildShape::Record(record) => record.subs.keys().copied().collect(),
                _ => panic!("mapping objects are records"),
            })
            .collect()
    }

    #[test]
    fn mapping_objects_declare_max_mappings_entries() {
        for (pdos, max_mappings) in [
            ("", 8u8),
            ("max_mappings = 1", 1),
            ("max_mappings = 2", 2),
            ("max_mappings = 64", 64),
        ] {
            let subs = mapping_subs(&elaborate(pdos));
            // 2 RPDOs and 3 TPDOs
            assert_eq!(5, subs.len());
            // Sub 0, the count, then one sub per entry
            let expected: Vec<u8> = (0..=max_mappings).collect();
            for object_subs in subs {
                assert_eq!(expected, object_subs);
            }
        }
    }
}

#[cfg(test)]
mod emcy_tests {
    use super::*;

    fn config(extra: &str) -> DeviceConfig {
        DeviceConfig::load_from_str(&format!(
            r#"
            device_name = "test"
            [identity]
            vendor_id = 0
            product_code = 1
            revision_number = 2
            {extra}
            "#
        ))
        .unwrap()
    }

    fn find(specs: &[ObjectBuildSpec], index: u16) -> Option<&ObjectBuildSpec> {
        specs.iter().find(|s| s.index == index)
    }

    #[test]
    fn test_no_emcy_objects_without_emcy_section() {
        let specs = config("").elaborate().unwrap();
        for index in [0x1003, 0x1014, 0x1015] {
            assert!(find(&specs, index).is_none(), "0x{index:x}");
        }
        let error_register = find(&specs, 0x1001).unwrap();
        assert_eq!(
            error_register.implementation,
            ObjectImplementation::Generated
        );
    }

    #[test]
    fn test_emcy_objects() {
        let specs = config("[emcy]\nhistory_size = 5\ninhibit_time = 20")
            .elaborate()
            .unwrap();

        let error_register = find(&specs, 0x1001).unwrap();
        assert_eq!(
            error_register.implementation,
            ObjectImplementation::System(SystemObjectKind::ErrorRegister)
        );
        let ObjectBuildShape::Var(var) = &error_register.shape else {
            panic!("0x1001 is not a VAR")
        };
        assert_eq!(var.value.data_type, DataType::UInt8);
        assert_eq!(var.value.access_type, AccessType::Ro);

        let history = find(&specs, 0x1003).unwrap();
        assert_eq!(history.parameter_name, "Pre-defined Error Field");
        assert_eq!(
            history.implementation,
            ObjectImplementation::System(SystemObjectKind::ErrorHistory)
        );
        let ObjectBuildShape::Array(array) = &history.shape else {
            panic!("0x1003 is not an ARRAY")
        };
        assert_eq!(array.elements().len(), 5);
        assert_eq!(array.sub0_spec().access_type, AccessType::Rw);
        for element in array.elements() {
            assert_eq!(element.data_type, DataType::UInt32);
            assert_eq!(element.access_type, AccessType::Ro);
            assert_eq!(element.pdo_mapping, PdoMappable::None);
            assert!(!element.persist);
        }

        let cob_id = find(&specs, 0x1014).unwrap();
        assert_eq!(cob_id.parameter_name, "COB-ID EMCY");
        assert_eq!(
            cob_id.implementation,
            ObjectImplementation::System(SystemObjectKind::EmcyCobId)
        );
        let ObjectBuildShape::Var(var) = &cob_id.shape else {
            panic!("0x1014 is not a VAR")
        };
        assert_eq!(var.value.data_type, DataType::UInt32);
        assert_eq!(var.value.access_type, AccessType::Rw);
        assert!(var.value.persist);

        let inhibit = find(&specs, 0x1015).unwrap();
        assert_eq!(inhibit.parameter_name, "Inhibit Time EMCY");
        assert_eq!(
            inhibit.implementation,
            ObjectImplementation::System(SystemObjectKind::EmcyInhibitTime)
        );
        let ObjectBuildShape::Var(var) = &inhibit.shape else {
            panic!("0x1015 is not a VAR")
        };
        assert_eq!(var.value.data_type, DataType::UInt16);
        assert_eq!(var.value.access_type, AccessType::Rw);
        assert!(var.value.persist);
        assert_eq!(var.value.default_value, Some(DefaultValue::Integer(20)));
    }
}
