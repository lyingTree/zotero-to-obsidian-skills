//! Portable Astra regression fixture. These checks compare literal fixture
//! structures and tokens only; they do not judge translation or mathematics.
use serde_json::Value;
use std::collections::BTreeSet;

fn fixture()->Value{serde_json::from_str(include_str!("fixtures/astra/paper-regression.json")).unwrap()}
fn text(v:&Value)->String{v.as_str().unwrap_or("<missing>").to_string()}
fn nodes(v:&Value)->BTreeSet<String>{v["nodes"].as_array().unwrap().iter().map(text).collect()}
fn edges(v:&Value)->BTreeSet<(String,String,String)>{
    v["edges"].as_array().unwrap().iter().map(|e|(text(&e["from"]),text(&e["to"]),text(&e["label"]))).collect()
}
fn edge_text(e:&(String,String,String))->String{format!("({} -[{}]-> {})",e.0,e.2,e.1)}
fn diagram_findings(source:&Value,candidate:&Value)->Vec<String>{
    let mut out=Vec::new();let(sn,cn)=(nodes(source),nodes(candidate));let(se,ce)=(edges(source),edges(candidate));
    for n in sn.difference(&cn){out.push(format!("diagram.missing_node: {n}"));}
    for n in cn.difference(&sn){out.push(format!("diagram.extra_node: {n}"));}
    for e in se.difference(&ce){out.push(format!("diagram.missing_edge: {}",edge_text(e)));}
    for e in ce.difference(&se){out.push(format!("diagram.unexpected_edge: {}",edge_text(e)));}out
}
fn result_label(result:&Value)->String{
    let prefix=match result["kind"].as_str().unwrap(){"proposition"=>"命题","corollary"=>"推论",other=>other};
    format!("{prefix}{}",text(&result["number"]))
}
fn result_findings(source:&Value,candidate:&Value)->Vec<String>{
    let mut out=Vec::new();let results=source["results"].as_array().unwrap();
    for r in results{
        let id=text(&r["id"]);let want=result_label(r);let got=candidate["headings"].get(id.as_str()).map(text).unwrap_or_else(||"<missing>".into());
        if got!=want{out.push(format!("result.{id}: expected {want}, got {got}"));}
    }
    for x in source["cross_references"].as_array().unwrap(){
        let id=text(&x["id"]);let target=text(&x["result"]);
        let result=results.iter().find(|r|text(&r["id"])==target).unwrap();let want=result_label(result);
        let got=candidate["cross_references"].get(id.as_str()).map(text).unwrap_or_else(||"<missing>".into());
        if got!=want{out.push(format!("cross_reference.{id}: expected {want}, got {got}"));}
    }out
}
fn intro_findings(source:&Value,candidate:&Value)->Vec<String>{
    let mut out=Vec::new();let body=text(&candidate["intro_item_5"]);
    for claim in source["intro_item_5"]["claims"].as_array().unwrap(){
        let missing=claim["markers"].as_array().unwrap().iter().map(text).filter(|m|!body.contains(m)).collect::<Vec<_>>();
        if !missing.is_empty(){out.push(format!("intro_item_5.{}: missing {}",text(&claim["id"]),missing.join(", ")));}
    }out
}

#[test]
fn astra_fixture_keeps_mechanical_structure_and_source_review_separate(){
    let f=fixture();let source=&f;let correct=&f["correct"];let wrong=&f["wrong"];
    assert_eq!(f["source_fidelity"],"not_assessed");
    assert_eq!(f["manual_source_review"]["status"],"reviewed_excerpts");
    assert_eq!(f["mechanical_checks"].as_array().unwrap().len(),4);
    assert!(f["manual_source_review"]["unverified"].as_array().unwrap().len()>=3);
    assert_eq!(source["diagram"]["nodes"].as_array().unwrap().len(),7);
    assert_eq!(source["diagram"]["edges"].as_array().unwrap().len(),9);
    assert_eq!(source["results"].as_array().unwrap().len(),3);
    assert_eq!(source["cross_references"].as_array().unwrap().len(),3);
    assert_eq!(source["intro_item_5"]["claims"].as_array().unwrap().len(),2);
    assert_eq!(diagram_findings(&source["diagram"],&correct["diagram"]),Vec::<String>::new());
    assert_eq!(result_findings(source,correct),Vec::<String>::new());
    assert_eq!(intro_findings(source,correct),Vec::<String>::new());

    let diagram=diagram_findings(&source["diagram"],&wrong["diagram"]);
    assert!(diagram.iter().any(|m|m.contains("extra_node")&&m.contains("\\Omega_{n,q}^N(u,v)")),"{diagram:?}");
    assert!(diagram.iter().any(|m|m.contains("missing_edge")&&m.contains("d_{n+N-q}^{N-q}")),"{diagram:?}");
    assert!(diagram.iter().any(|m|m.contains("missing_edge")&&m.contains("\\Omega_{n-q}^N(G_u)")&&m.contains("\\Omega_{n-q}^N(G_v)")),"{diagram:?}");
    assert!(diagram.iter().any(|m|m.contains("unexpected_edge")&&m.contains("\\Omega_{n+N-q}^N(G_v)")),"{diagram:?}");

    let results=result_findings(source,wrong);
    assert!(results.iter().any(|m|m.starts_with("result.functoriality: expected 命题4.1, got 命题2")),"{results:?}");
    assert!(results.iter().any(|m|m.starts_with("cross_reference.intro_functoriality: expected 命题4.1, got 命题1")),"{results:?}");

    let intro=intro_findings(source,wrong);
    assert!(intro.iter().any(|m|m.starts_with("intro_item_5.h0_first_contact")),"{intro:?}");
    assert!(intro.iter().any(|m|m.starts_with("intro_item_5.eigenvalue_partly_formed")),"{intro:?}");
}