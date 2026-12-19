from xml.sax._exceptions import *
from xml.sax.handler import feature_validation, feature_namespaces
from xml.sax.handler import feature_namespace_prefixes  # prose: skip
from xml.sax.handler import feature_external_ges, feature_external_pes
from xml.sax.handler import feature_string_interning
from xml.sax.handler import property_xml_string, property_interning_dict

USED = (
    feature_validation,
    feature_namespaces,
    feature_namespace_prefixes,
    feature_external_ges,
    feature_external_pes,
    feature_string_interning,
    property_xml_string,
    property_interning_dict,
)
