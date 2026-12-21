export const documents = {
  setup_teams: `query SetupTeams($limit:Int!,$after:String){teams(first:$limit,after:$after){nodes{id name key} pageInfo{hasNextPage endCursor}}}`,
  access: `query HootAccess { organization { id } projects(first:1) { nodes { id } } teams(first:1) { nodes { id } } }`,
  issue: `query HootIssue($id:String!){issue(id:$id){id identifier title url state{name} team{key} project{id name}}}`,
  issueCreate: `mutation($input:IssueCreateInput!){issueCreate(input:$input){success issue{id identifier url title project{id name} team{id key} state{name}}}}`,
  commentCreate: `mutation($input:CommentCreateInput!){commentCreate(input:$input){success comment{issue{id identifier url title project{id name} team{key} state{name}}}}}`,
  issueUpdate: `mutation($id:String!,$input:IssueUpdateInput!){issueUpdate(id:$id,input:$input){success issue{id identifier url title project{id name} team{key} state{name}}}}`,
  team: `query HootTeam($key:String!){teams(first:2,filter:{key:{eq:$key}}){nodes{id key}}}`,
  open_issues: `query HootOpen($filter:IssueFilter!,$after:String){issues(first:10,after:$after,filter:$filter){nodes{id identifier url title project{id name} team{key} state{name type}} pageInfo{hasNextPage endCursor}}}`,
  search: `query HootSearch($filter:IssueFilter!){issues(first:10,filter:$filter){nodes{id identifier url title project{id name} team{key} state{name}} pageInfo{hasNextPage}}}`,
  target: `query HootTarget($id:String!){issue(id:$id){id identifier title url project{id name} team{key states(first:50){nodes{id name}}} state{name type} attachments(first:20){nodes{url}}}}`,
  projects: `query HootProjects($filter:ProjectFilter,$after:String) {
  projects(first:20,after:$after,filter:$filter) {
    nodes { id name status { name } teams(first:10) { nodes { key } pageInfo { hasNextPage } } }
    pageInfo { hasNextPage endCursor }
  }
}`,
  teams: `query HootTeams($filter:TeamFilter,$after:String) {
  teams(first:30,after:$after,filter:$filter) {
    nodes { id name key }
    pageInfo { hasNextPage endCursor }
  }
}`,
  project: `query HootProject($filter:ProjectFilter) {
  projects(first:6,filter:$filter) {
    nodes { id name status { name } startDate targetDate
      teams(first:50) { nodes { id name key } pageInfo { hasNextPage } }
    }
    pageInfo { hasNextPage endCursor }
  }
}`,
};
