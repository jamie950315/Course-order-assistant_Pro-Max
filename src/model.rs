use serde::{Deserialize, Deserializer};
use tabled::Tabled;

use crate::analysis::Capacity;

#[derive(Debug, Deserialize, Tabled)]
pub struct Course {
    #[serde(alias = "CourseNo")]
    #[tabled(rename = "課程代碼")]
    pub course_id: String,
    #[serde(alias = "AllStudent")]
    #[tabled(rename = "選課人數")]
    pub student_count: i32,
    #[serde(
        default,
        alias = "Restrict1",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(skip)]
    pub restrict1: String,
    #[serde(
        default,
        alias = "Restrict2",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(skip)]
    pub restrict2: String,
    #[serde(skip)]
    #[tabled(rename = "人數上限")]
    pub student_limit: String,
    #[serde(skip)]
    #[tabled(skip)]
    pub capacity: Capacity,
    #[serde(
        default,
        alias = "CourseTeacher",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "授課老師")]
    pub course_teacher: String,
    #[serde(
        default,
        alias = "CourseName",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "課程名稱")]
    pub course_name: String,
    #[serde(default, alias = "Node", deserialize_with = "deserialize_null_default")]
    #[tabled(rename = "上課星期節次")]
    pub node: String,
    #[serde(
        default,
        alias = "ClassRoomNo",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "上課教室")]
    pub class_room_no: String,
    #[serde(
        default,
        alias = "CreditPoint",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "學分")]
    pub course_times: String,
    #[serde(
        default,
        alias = "Contents",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(skip)]
    pub contents: String,
    #[serde(
        default,
        alias = "RequireOption",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "必選修")]
    pub require_option: String,
    #[serde(
        default,
        alias = "AllYear",
        deserialize_with = "deserialize_null_default"
    )]
    #[tabled(rename = "全半")]
    pub all_year: String,
    #[serde(default)]
    #[tabled(rename = "選上機率(%)[忽略志願序]")]
    pub success_rate: f32,
    #[serde(default)]
    #[tabled(rename = "選課比例")]
    pub choice_rate: f32,
}

#[derive(Debug, Clone)]
pub struct StudentIdentity {
    pub program_type: String, // 四技、二專等
    pub department: String,   // 系所
    pub grade: String,        // 年級
}

#[derive(Debug, Deserialize)]
pub struct CourseDetailResponse {
    #[serde(alias = "Display")]
    pub display: String,
    #[serde(alias = "Result")]
    pub result: Vec<CourseDetail>,
}

#[derive(Debug, Deserialize)]
pub struct CourseDetail {
    #[serde(alias = "EducationCode")]
    pub education_code: String,
    #[serde(alias = "DepartmentAliase")]
    pub department_aliase: String,
    #[serde(alias = "Restrict")]
    pub restrict: String,
    #[serde(alias = "Persons")]
    pub persons: i32,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}
